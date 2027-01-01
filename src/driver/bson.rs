//! BSON as `mongodump` writes it: documents one after another, gzipped or not (bsonspec.org). There are no options.
//!
//! Every value becomes plain JSON, the same the JSON driver makes of Extended JSON: an ObjectId is its 24 hex digits, a
//! date is `YYYY-MM-DDTHH:MM:SS.sssZ` (years outside 0000..=9999 have a sign and at least six digits, as in
//! ISO 8601), binary data is hex, a UUID has its dashes, a Decimal128 is the text MongoDB prints.
//!
//! Nothing is lost in silence: bytes of a string that are not UTF-8 are written as `\xNN`, a field that a document has
//! twice is kept as `name#2`, and both are said once on stderr.
//!
//! Building the values is what takes the time, so documents are read a batch at a time and the batch is decoded by
//! several threads. The batch is what bounds the memory. Passing over a document builds nothing.

mod decimal;

use super::documents::{self, Documents};
use super::{Driver, Options, RecordSource, Table, csv};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::map::Entry;
use serde_json::{Map, Number, Value};
use std::collections::VecDeque;
use std::ffi::CStr;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const DRIVER: Driver = Driver {
    name: "bson",
    extensions: &["bson", "bson.gz"],
    explicit_nulls: true,
    open,
    survey: Some(survey),
    identity: None,
};

/// MongoDB stops at 16 MB and a little more for its own documents, other writers of BSON may not
const MAX_DOCUMENT: usize = 64 * 1024 * 1024;
/// MongoDB stops at 100 levels. Every level is a call of the decoder: a hostile file must not run out of stack
const MAX_DEPTH: usize = 200;
/// A batch ends once it has this many bytes or documents
const BATCH_BYTES: usize = 2 * 1024 * 1024;
const BATCH_DOCUMENTS: usize = 8192;
/// More threads gain little: what they build is taken apart by one
const MAX_THREADS: usize = 6;

fn reader(path: &Path, _: &Options) -> Result<Box<dyn Documents>> {
    let read = Arc::new(AtomicU64::new(0));
    let input = csv::unpacked(path, read.clone())?;
    Ok(Box::new(Bson::new(input, read)))
}

fn open(path: &Path, options: &Options) -> Result<Box<dyn RecordSource>> {
    documents::open(path, options, reader)
}

fn survey(path: &Path, options: &Options, sample: usize) -> Result<Vec<Table>> {
    documents::survey(path, options, sample, reader)
}

struct Bson {
    input: BufReader<Box<dyn Read + Send>>,
    read: Arc<AtomicU64>,
    /// The bytes of the batch, one document after another, kept to be used again
    batch: Vec<u8>,
    /// Decoded and not yet taken
    ready: VecDeque<Result<Map<String, Value>>>,
    /// What stopped the reading of a batch, for after the documents before it
    failure: Option<anyhow::Error>,
    /// Documents read or passed over
    passed: u64,
    /// Where the next one starts in the unpacked bytes
    offset: u64,
    threads: usize,
    said: Said,
}

/// A document of the batch
struct Raw {
    /// Where it is in the batch
    start: usize,
    end: usize,
    /// Its place in the file, from 1, and its first byte
    number: u64,
    offset: u64,
}

impl Bson {
    fn new(input: Box<dyn Read + Send>, read: Arc<AtomicU64>) -> Self {
        Self {
            input: BufReader::with_capacity(1 << 18, input),
            read,
            batch: Vec::new(),
            ready: VecDeque::new(),
            failure: None,
            passed: 0,
            offset: 0,
            threads: std::thread::available_parallelism().map_or(1, |cores| cores.get().min(MAX_THREADS)),
            said: Said::default(),
        }
    }

    fn place(&self) -> String {
        format!("document {} at byte {}", self.passed + 1, self.offset)
    }

    /// Goes over the next document, adding it to the batch if it is to be kept. False at the end of the file. The
    /// memory grows with what is really there, not with what a length says.
    fn advance(&mut self, keep: bool) -> Result<bool> {
        let place = || format!("document {} at byte {}: cannot read the file", self.passed + 1, self.offset);
        if self.input.fill_buf().with_context(place)?.is_empty() {
            return Ok(false);
        }
        let mut head = [0; 4];
        self.input
            .read_exact(&mut head)
            .with_context(|| format!("{}: the file ends inside the length of a document", self.place()))?;
        let size = i32::from_le_bytes(head);
        let Some(size) = usize::try_from(size).ok().filter(|size| (5..=MAX_DOCUMENT).contains(size)) else {
            bail!("{}: a document cannot be {size} bytes long, the file is damaged or is not BSON", self.place());
        };

        if keep {
            self.batch.extend_from_slice(&head);
        }
        let mut left = size - head.len();
        let mut last = 0;
        while left > 0 {
            let chunk = match self.input.fill_buf() {
                Ok(chunk) => chunk,
                Err(error) => return Err(anyhow!(error).context(format!("{}: cannot read the file", self.place()))),
            };
            if chunk.is_empty() {
                let missing = left;
                bail!("{}: the file is cut short, {missing} of {size} bytes of the document are missing", self.place());
            }
            let count = chunk.len().min(left);
            if keep {
                self.batch.extend_from_slice(&chunk[..count]);
            }
            last = chunk[count - 1];
            self.input.consume(count);
            left -= count;
        }
        if last != 0 {
            bail!("{}: the document does not end where its length says, the file is damaged", self.place());
        }
        self.offset += size as u64;
        self.passed += 1;
        Ok(true)
    }

    /// Reads the next batch and decodes it
    fn fill(&mut self) -> Result<()> {
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        self.batch.clear();
        let mut documents = Vec::new();
        while self.batch.len() < BATCH_BYTES && documents.len() < BATCH_DOCUMENTS {
            let (start, offset) = (self.batch.len(), self.offset);
            match self.advance(true) {
                Ok(true) => documents.push(Raw {
                    start,
                    end: self.batch.len(),
                    number: self.passed,
                    offset,
                }),
                Ok(false) => break,
                Err(error) if documents.is_empty() => return Err(error),
                Err(error) => {
                    self.failure = Some(error);
                    break;
                }
            }
        }

        let (batch, said) = (&self.batch, &self.said);
        let decode_all = |documents: &[Raw]| {
            let mut decoder = Decoder::new(said);
            documents.iter().map(|raw| decoder.decode(&batch[raw.start..raw.end], raw)).collect::<Vec<_>>()
        };
        // A few documents are not worth the threads
        if self.threads < 2 || documents.len() < 64 {
            self.ready.extend(decode_all(&documents));
            return Ok(());
        }
        let share = documents.len().div_ceil(self.threads);
        let ready = &mut self.ready;
        std::thread::scope(|scope| {
            let running: Vec<_> = documents.chunks(share).map(|part| scope.spawn(move || decode_all(part))).collect();
            for thread in running {
                ready.extend(thread.join().map_err(|_| anyhow!("the decoding of a document crashed"))?);
            }
            Ok(())
        })
    }
}

impl Documents for Bson {
    fn next_document(&mut self) -> Result<Option<Map<String, Value>>> {
        if self.ready.is_empty() {
            self.fill()?;
        }
        self.ready.pop_front().transpose()
    }

    fn skip_document(&mut self) -> Result<bool> {
        if self.ready.pop_front().is_some() {
            return Ok(true);
        }
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        self.advance(false)
    }

    fn bytes_read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }
}

/// Which of the warnings were given already
#[derive(Default)]
struct Said {
    not_utf8: AtomicBool,
    repeated: AtomicBool,
}

/// Turns documents into values, each thread has its own
struct Decoder<'s> {
    said: &'s Said,
    /// The document being decoded and where it starts
    number: u64,
    offset: u64,
    /// The fields of the objects that are being built. An object is made once their number is known: growing it field
    /// by field costs more than the rest of the decoding
    fields: Vec<(String, Value)>,
}

impl<'s> Decoder<'s> {
    fn new(said: &'s Said) -> Self {
        Self {
            said,
            number: 0,
            offset: 0,
            fields: Vec::new(),
        }
    }

    fn decode(&mut self, bytes: &[u8], raw: &Raw) -> Result<Map<String, Value>> {
        (self.number, self.offset) = (raw.number, raw.offset);
        self.fields.clear();
        self.object(bytes, 1).with_context(|| format!("document {} at byte {}", raw.number, raw.offset))
    }

    /// The elements of the document that is all of `bytes`, whose length is already checked
    fn elements<'a>(&mut self, bytes: &'a [u8], depth: usize, mut add: impl FnMut(&mut Self, &'a [u8], Value)) -> Result<()> {
        if depth > MAX_DEPTH {
            bail!("documents are nested more than {MAX_DEPTH} levels deep");
        }
        let Some((0, body)) = bytes.get(4..).and_then(<[u8]>::split_last) else {
            bail!("a document does not end where its length says");
        };
        let mut input = Input(body);
        while !input.0.is_empty() {
            let kind = input.byte()?;
            let name = input.cstring()?;
            let value = self
                .value(kind, &mut input, depth)
                .with_context(|| format!("field \"{}\"", String::from_utf8_lossy(name)))?;
            add(self, name, value);
        }
        Ok(())
    }

    fn object(&mut self, bytes: &[u8], depth: usize) -> Result<Map<String, Value>> {
        let first = self.fields.len();
        self.elements(bytes, depth, |decoder, name, value| {
            let name = decoder.text(name);
            decoder.fields.push((name, value));
        })?;
        let mut object = Map::with_capacity(self.fields.len() - first);
        let mut repeated = Vec::new();
        for (name, value) in self.fields.drain(first..) {
            match object.entry(name) {
                Entry::Vacant(entry) => {
                    entry.insert(value);
                }
                Entry::Occupied(entry) => repeated.push((entry.key().clone(), value)),
            }
        }
        // After all the others, so that a field really called `name#2` keeps its name
        for (name, value) in repeated {
            let mut number = 2u32;
            let mut other = format!("{name}#{number}");
            while object.contains_key(&other) {
                number += 1;
                other = format!("{name}#{number}");
            }
            if !self.said.repeated.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "warning: document {} at byte {}: the field \"{name}\" is there twice, the next one is kept as \"{other}\" (said once)",
                    self.number, self.offset
                );
            }
            object.insert(other, value);
        }
        Ok(object)
    }

    fn text(&self, bytes: &[u8]) -> String {
        if let Ok(text) = std::str::from_utf8(bytes) {
            return text.to_string();
        }
        if !self.said.not_utf8.swap(true, Ordering::Relaxed) {
            eprintln!(
                "warning: document {} at byte {}: a string is not valid UTF-8, its other bytes are written as \\xNN (said once)",
                self.number, self.offset
            );
        }
        let mut text = String::with_capacity(bytes.len());
        for chunk in bytes.utf8_chunks() {
            text.push_str(chunk.valid());
            for byte in chunk.invalid() {
                let _ = write!(text, "\\x{byte:02x}");
            }
        }
        text
    }

    fn value(&mut self, kind: u8, input: &mut Input, depth: usize) -> Result<Value> {
        Ok(match kind {
            0x01 => double(f64::from_le_bytes(input.array()?)),
            // A string, JavaScript code, a symbol
            0x02 | 0x0d | 0x0e => Value::String(self.text(input.string()?)),
            0x03 => Value::Object(self.object(input.document()?, depth + 1)?),
            // An array is a document whose names are the positions
            0x04 => {
                let first = self.fields.len();
                // The positions are left empty, which allocates nothing
                self.elements(input.document()?, depth + 1, |decoder, _, value| decoder.fields.push((String::new(), value)))?;
                Value::Array(self.fields.drain(first..).map(|(_, value)| value).collect())
            }
            0x05 => Value::String(binary(input)?),
            // Undefined, null
            0x06 | 0x0a => Value::Null,
            0x07 => Value::String(hex(input.take(12)?)),
            0x08 => match input.byte()? {
                0 => Value::Bool(false),
                1 => Value::Bool(true),
                other => bail!("{other} is not a boolean"),
            },
            0x09 => Value::String(datetime(input.int64()?)),
            0x0b => {
                let pattern = self.text(input.cstring()?);
                let flags = self.text(input.cstring()?);
                Value::String(format!("/{pattern}/{flags}"))
            }
            // DBPointer, long gone: what it points to, as a DBRef has it
            0x0c => {
                let namespace = self.text(input.string()?);
                let id = hex(input.take(12)?);
                Value::Object(Map::from_iter([("$ref".to_string(), Value::String(namespace)), ("$id".to_string(), Value::String(id))]))
            }
            // Code with the scope it runs in: the code is the value
            0x0f => {
                let length = input.length(14)?;
                let mut whole = Input(input.take(length - 4)?);
                let code = self.text(whole.string()?);
                self.object(whole.document()?, depth + 1)?;
                if !whole.0.is_empty() {
                    bail!("code with a scope is longer than its parts");
                }
                Value::String(code)
            }
            0x10 => Value::from(input.int32()?),
            // A timestamp of the oplog: a counter, then the seconds
            0x11 => {
                let increment = u32::from_le_bytes(input.array()?);
                let seconds = u32::from_le_bytes(input.array()?);
                Value::Object(Map::from_iter([("t".to_string(), Value::from(seconds)), ("i".to_string(), Value::from(increment))]))
            }
            0x12 => Value::from(input.int64()?),
            0x13 => Value::String(decimal::to_string(input.array()?)),
            0x7f => Value::from("MaxKey"),
            0xff => Value::from("MinKey"),
            other => bail!("unknown type 0x{other:02x}, the file is damaged"),
        })
    }
}

/// What is left of the document being decoded
struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let Some((taken, rest)) = self.0.split_at_checked(count) else {
            bail!("a value goes past the end of its document");
        };
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut array = [0; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn int32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    fn int64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    /// A length, which counts at least `least`
    fn length(&mut self, least: usize) -> Result<usize> {
        let length = self.int32()?;
        match usize::try_from(length) {
            Ok(value) if value >= least => Ok(value),
            _ => bail!("{length} is not a length"),
        }
    }

    /// Bytes up to a zero
    fn cstring(&mut self) -> Result<&'a [u8]> {
        let text = CStr::from_bytes_until_nul(self.0).map_err(|_| anyhow!("a name does not end"))?.to_bytes();
        self.0 = &self.0[text.len() + 1..];
        Ok(text)
    }

    /// A length, the bytes and a zero, which the length counts too
    fn string(&mut self) -> Result<&'a [u8]> {
        let length = self.length(1)?;
        match self.take(length)?.split_last() {
            Some((0, text)) => Ok(text),
            _ => bail!("a string does not end where its length says"),
        }
    }

    /// All of a document: its length, its elements and a zero
    fn document(&mut self) -> Result<&'a [u8]> {
        let whole = self.0;
        let length = self.length(5)?;
        self.take(length - 4)?;
        Ok(&whole[..length])
    }
}

/// JSON has no number for what is not finite
fn double(value: f64) -> Value {
    match Number::from_f64(value) {
        Some(number) => Value::Number(number),
        None if value.is_nan() => Value::from("NaN"),
        None if value > 0.0 => Value::from("Infinity"),
        None => Value::from("-Infinity"),
    }
}

fn binary(input: &mut Input) -> Result<String> {
    let length = input.length(0)?;
    let subtype = input.byte()?;
    let mut data = input.take(length)?;
    // The old binary subtype has its length twice
    if subtype == 2 {
        let mut inner = Input(data);
        if inner.length(0)? + 4 != length {
            bail!("the two lengths of binary data do not agree");
        }
        data = inner.0;
    }
    let mut text = hex(data);
    if matches!(subtype, 3 | 4) && data.len() == 16 {
        for at in [20, 16, 12, 8] {
            text.insert(at, '-');
        }
    }
    Ok(text)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2 + 4);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

/// Milliseconds since 1970 in UTC. Every i64 has its text, chrono stops long before that
fn datetime(milliseconds: i64) -> String {
    let days = milliseconds.div_euclid(86_400_000);
    let time = milliseconds.rem_euclid(86_400_000);
    // The calendar in eras of 400 years that start on the first of March, after Howard Hinnant's `civil_from_days`
    let from_march = days + 719_468;
    let era = from_march.div_euclid(146_097);
    let day_of_era = from_march.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);

    let mut text = String::with_capacity(24);
    let _ = if (0..=9999).contains(&year) {
        write!(text, "{year:04}")
    } else {
        write!(text, "{year:+07}")
    };
    let _ = write!(
        text,
        "-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        time / 3_600_000,
        time / 60_000 % 60,
        time / 1000 % 60,
        time % 1000
    );
    text
}

#[cfg(test)]
mod tests;
