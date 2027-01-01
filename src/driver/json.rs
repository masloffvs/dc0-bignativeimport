//! JSON of any size, gzipped or not, in UTF-8 or UTF-16 with a byte order mark: objects one after another (JSON Lines or
//! pretty printed), an array of objects, or an object that wraps such an array. MongoDB Extended JSON becomes plain
//! values. Only one document at a time is in memory.
//!
//! Options: `wrapper`, the key of the object that holds the array. It is detected when missing.

mod extended;
mod number;
mod scan;
#[cfg(test)]
mod tests;

use super::documents::{self, Documents};
use super::{Driver, Options, RecordSource, Table};
use anyhow::{Context, Result, anyhow, bail};
use encoding_rs::{UTF_16BE, UTF_16LE};
use encoding_rs_io::DecodeReaderBytesBuilder;
use scan::{Reach, Scanner};
use serde_json::{Map, Value};
use std::io::{Cursor, Read};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};

pub const DRIVER: Driver = Driver {
    name: "json",
    extensions: &["json", "ndjson", "jsonl", "json.gz", "ndjson.gz", "jsonl.gz"],
    explicit_nulls: true,
    open,
    survey: Some(survey),
    identity: None,
};

/// The largest document that is read. MongoDB keeps them under 16 MB, dc0 takes rows under 8 MB.
const LIMIT: usize = 64 * 1024 * 1024;
/// Documents are parsed by this much text at a time, on several threads
const BATCH: usize = 4 * 1024 * 1024;
/// More threads than that wait for the one that takes the documents
const THREADS: usize = 8;
/// Keys under which the rows of a wrapper usually are
const USUAL: &[&str] = &["data", "items", "records", "rows", "results", "documents", "docs"];

fn reader(path: &Path, options: &Options) -> Result<Box<dyn Documents>> {
    Ok(Box::new(Json::open(path, options, LIMIT)?))
}

fn open(path: &Path, options: &Options) -> Result<Box<dyn RecordSource>> {
    documents::open(path, options, reader)
}

fn survey(path: &Path, options: &Options, sample: usize) -> Result<Vec<Table>> {
    documents::survey(path, options, sample, reader)
}

/// The text of the file as UTF-8, without a byte order mark
fn text(path: &Path, read: Arc<AtomicU64>) -> Result<Box<dyn Read + Send>> {
    let mut input = super::csv::unpacked(path, read)?;
    let mut head = Vec::new();
    input.by_ref().take(3).read_to_end(&mut head).with_context(|| format!("cannot read {}", path.display()))?;
    let encoding = match head.as_slice() {
        [0xff, 0xfe, ..] => Some(UTF_16LE),
        [0xfe, 0xff, ..] => Some(UTF_16BE),
        // Not through a decoder: it would replace what is not UTF-8 in silence, the parser refuses it
        [0xef, 0xbb, 0xbf] => return Ok(input),
        _ => None,
    };
    let whole = Cursor::new(head).chain(input);
    Ok(match encoding {
        Some(encoding) => Box::new(
            DecodeReaderBytesBuilder::new()
                .encoding(Some(encoding))
                .bom_override(true)
                .strip_bom(true)
                .build_with_buffer(whole, vec![0; 1 << 16])?,
        ),
        None => Box::new(whole),
    })
}

/// A value where something else should be, as a person would call it
fn called(byte: Option<u8>) -> String {
    match byte {
        None => "the end of the file".to_string(),
        Some(b'"') => "a string".to_string(),
        Some(b'[') => "an array".to_string(),
        Some(b'{') => "an object".to_string(),
        Some(b'-' | b'0'..=b'9') => "a number".to_string(),
        Some(byte) if byte.is_ascii_graphic() => format!("\"{}\"", byte as char),
        Some(byte) => format!("the byte 0x{byte:02x}"),
    }
}

/// Takes the byte that has to be next
fn expect(scanner: &mut Scanner, byte: u8) -> Result<()> {
    let found = scanner.peek()?;
    if found != Some(byte) {
        bail!(
            "line {}, byte {}: expected \"{}\", found {}",
            scanner.line(),
            scanner.position(),
            byte as char,
            called(found)
        );
    }
    scanner.take(1);
    Ok(())
}

/// The next key of an object whose `{` is taken, with its `:`; none when the object is closed
fn member(scanner: &mut Scanner, first: bool, limit: usize) -> Result<Option<String>> {
    if scanner.peek()? == Some(b'}') {
        scanner.take(1);
        return Ok(None);
    }
    if !first {
        expect(scanner, b',')?;
    }
    let found = scanner.peek()?;
    let (line, at) = (scanner.line(), scanner.position());
    let length = match found {
        Some(b'"') => scanner.value(limit)?,
        found => bail!("line {line}, byte {at}: expected a key in quotes, found {}", called(found)),
    };
    let Reach::End(length) = length else {
        bail!("line {line}, byte {at}: a key that does not end, the file is cut short or damaged");
    };
    let key: String = serde_json::from_slice(scanner.bytes(length)).with_context(|| format!("line {line}, byte {at}: a damaged key"))?;
    scanner.take(length);
    expect(scanner, b':')?;
    Ok(Some(key))
}

/// What the value of a member is
#[derive(PartialEq)]
enum Held {
    /// An array whose first item is an object
    Objects,
    EmptyArray,
    Other,
}

/// Takes the value of a member. Returns what it is, or none when it does not end within the limit: then it says what it
/// is at least.
fn pass(scanner: &mut Scanner, limit: usize) -> Result<(Held, bool)> {
    let mut held = Held::Other;
    let found = scanner.peek()?;
    let (line, at) = (scanner.line(), scanner.position());
    match found {
        Some(b'[') => {
            // The `[` is taken to look behind it, the rest is passed over item by item
            scanner.take(1);
            held = match scanner.peek()? {
                Some(b'{') => Held::Objects,
                Some(b']') => Held::EmptyArray,
                _ => Held::Other,
            };
            let start = scanner.position();
            let mut first = true;
            loop {
                match scanner.peek()? {
                    Some(b']') => break scanner.take(1),
                    Some(b',') if !first => scanner.take(1),
                    None => return Err(cut(line, at)),
                    Some(_) if first => {}
                    found => bail!("line {}, byte {}: expected \",\" or \"]\", found {}", scanner.line(), scanner.position(), called(found)),
                }
                first = false;
                let used = (scanner.position() - start) as usize;
                let Some(left) = limit.checked_sub(used) else { return Ok((held, false)) };
                match scanner.peek()? {
                    Some(b'{' | b'[' | b'"') => match scanner.value(left)? {
                        Reach::End(length) => scanner.take(length),
                        Reach::TooLong => return Ok((held, false)),
                        Reach::Cut => return Err(cut(line, at)),
                    },
                    _ => scanner.scalar()?,
                }
            }
        }
        Some(b'{' | b'"') => match scanner.value(limit)? {
            Reach::End(length) => scanner.take(length),
            Reach::TooLong => return Ok((held, false)),
            Reach::Cut => return Err(cut(line, at)),
        },
        None => return Err(cut(line, at)),
        Some(_) => scanner.scalar()?,
    }
    Ok((held, true))
}

fn cut(line: u64, at: u64) -> anyhow::Error {
    anyhow!("the file ends inside the value that starts on line {line}, byte {at}: it is cut short")
}

/// Looks at a file that starts with an object: is it the first of many documents, or a wrapper around them? Returns the
/// key of the array in a wrapper.
fn wrapper_of(mut scanner: Scanner, limit: usize) -> Result<Option<String>> {
    let start = scanner.position();
    scanner.take(1);
    let mut arrays = Vec::new();
    let (mut members, mut empty, mut identified) = (0, None, false);
    let mut first = true;
    loop {
        // A damaged first object is the first document, reading it says what is wrong with it
        let Ok(Some(key)) = member(&mut scanner, first, limit) else { break };
        first = false;
        members += 1;
        identified |= key == "_id";
        let used = (scanner.position() - start) as usize;
        let passed = match limit.checked_sub(used) {
            Some(left) => pass(&mut scanner, left),
            None => Ok((Held::Other, false)),
        };
        let Ok((held, ended)) = passed else { return Ok(None) };
        if !ended {
            // No document is this large: either the array that holds them, or a file that cannot be read
            if held == Held::Objects {
                return Ok(Some(key));
            }
            bail!(
                "the first object of the file is larger than {} MB and is not a wrapper of an array of objects: give the documents one per line or as an array",
                limit >> 20
            );
        }
        match held {
            Held::Objects => arrays.push(key),
            Held::EmptyArray => empty = Some(key),
            Held::Other => {}
        }
    }
    let size = scanner.position() - start;
    // Something follows: documents one after another
    if scanner.peek()?.is_some() {
        return Ok(None);
    }
    if members == 1 {
        return Ok(arrays.pop().or(empty));
    }
    let usual: Vec<&String> = arrays.iter().filter(|key| USUAL.contains(&key.as_str())).collect();
    if let [key] = usual.as_slice()
        && !identified
    {
        return Ok(Some((*key).clone()));
    }
    // Alone in the file and large: not one row
    if size > (limit / 64) as u64 {
        return match arrays.as_slice() {
            [] => Ok(None),
            [key] => Ok(Some(key.clone())),
            _ => Err(several(&arrays)),
        };
    }
    Ok(None)
}

fn several(keys: &[String]) -> anyhow::Error {
    anyhow!(
        "the file is one object with several arrays of objects (\"{}\"): which one holds the rows cannot be told, export that array alone",
        keys.join("\", \"")
    )
}

/// Where the reading is
enum State {
    /// Documents one after another
    Loose,
    /// In an array, before its first item or after an item
    Array {
        first: bool,
    },
    Done,
}

/// Documents parsed together, in their order. An error is the last: nothing is read after it.
type Batch = Vec<Result<Map<String, Value>>>;

/// The file and the place reached in it
struct Reading {
    scanner: Scanner,
    state: State,
    /// The key of the array in a wrapper
    wrapper: Option<String>,
    /// Documents taken so far
    count: u64,
    limit: usize,
    /// The text of the documents being parsed and where each is in it
    batch: Vec<u8>,
    places: Vec<Place>,
}

impl Reading {
    fn new(scanner: Scanner, wrapper: Option<String>, limit: usize) -> Self {
        Self {
            scanner,
            state: State::Loose,
            wrapper,
            count: 0,
            limit,
            batch: Vec::new(),
            places: Vec::new(),
        }
    }

    /// Goes to the array of the wrapper
    fn enter_wrapper(&mut self) -> Result<()> {
        let wanted = self.wrapper.clone().unwrap_or_default();
        expect(&mut self.scanner, b'{')?;
        let mut first = true;
        while let Some(key) = member(&mut self.scanner, first, self.limit)? {
            first = false;
            if key == wanted {
                expect(&mut self.scanner, b'[')?;
                self.state = State::Array { first: true };
                return Ok(());
            }
            self.pass_beside(&key)?;
        }
        bail!("there is no array \"{wanted}\" in the object of the file");
    }

    /// Passes over a member of the wrapper that is not the array of rows
    fn pass_beside(&mut self, key: &str) -> Result<()> {
        let (held, ended) = pass(&mut self.scanner, self.limit)?;
        let wanted = self.wrapper.as_deref().unwrap_or_default();
        // Under a usual name the other arrays are notes about the rows, otherwise rows could be lost here
        if held == Held::Objects && !USUAL.contains(&wanted) {
            return Err(several(&[wanted.to_string(), key.to_string()]));
        }
        if !ended {
            bail!("\"{key}\" beside the array \"{wanted}\" is larger than {} MB", self.limit >> 20);
        }
        Ok(())
    }

    /// The array is closed: nothing but the rest of the wrapper may follow
    fn finish(&mut self) -> Result<()> {
        self.state = State::Done;
        if self.wrapper.is_some() {
            while let Some(key) = member(&mut self.scanner, false, self.limit)? {
                if self.wrapper.as_ref() == Some(&key) {
                    bail!("the object of the file has the key \"{key}\" twice");
                }
                self.pass_beside(&key)?;
            }
        }
        if let Some(found) = self.scanner.peek()? {
            bail!(
                "line {}, byte {}: {} after the end of the {}",
                self.scanner.line(),
                self.scanner.position(),
                called(Some(found)),
                if self.wrapper.is_some() { "object" } else { "array" }
            );
        }
        Ok(())
    }

    /// Goes to the start of the next document, false when there is none
    fn advance(&mut self) -> Result<bool> {
        let found = match self.state {
            State::Done => return Ok(false),
            State::Loose => match self.scanner.peek()? {
                None => {
                    self.state = State::Done;
                    return Ok(false);
                }
                found => found,
            },
            State::Array { first } => {
                let found = match self.scanner.peek()? {
                    Some(b']') => {
                        self.scanner.take(1);
                        self.finish()?;
                        return Ok(false);
                    }
                    Some(b',') if !first => {
                        self.scanner.take(1);
                        self.scanner.peek()?
                    }
                    found if first || found.is_none() => found,
                    found => bail!(
                        "line {}, byte {}: expected \",\" or \"]\" after document {}, found {}",
                        self.scanner.line(),
                        self.scanner.position(),
                        self.count,
                        called(found)
                    ),
                };
                if found.is_none() {
                    bail!("the file ends before the array is closed, after {} documents: it is cut short", self.count);
                }
                found
            }
        };
        if found != Some(b'{') {
            bail!(
                "line {}, byte {}: document {} has to be an object, it is {}",
                self.scanner.line(),
                self.scanner.position(),
                self.count + 1,
                called(found)
            );
        }
        if let State::Array { first } = &mut self.state {
            *first = false;
        }
        Ok(true)
    }

    /// The length of the document that starts here
    fn reach(&mut self) -> Result<usize> {
        let (line, at) = (self.scanner.line(), self.scanner.position());
        let number = self.count + 1;
        match self.scanner.value(self.limit)? {
            Reach::End(length) => Ok(length),
            Reach::TooLong => bail!(
                "document {number} (line {line}, byte {at}) is larger than {} MB: a quote or a bracket is probably not closed",
                self.limit >> 20
            ),
            Reach::Cut => bail!("the file ends in the middle of document {number}, which starts on line {line}, byte {at}: it is cut short"),
        }
    }

    /// Passes over a document, false when there is none
    fn skip(&mut self) -> Result<bool> {
        if !self.advance()? {
            return Ok(false);
        }
        let length = self.reach()?;
        self.scanner.take(length);
        self.count += 1;
        Ok(true)
    }

    /// Adds the next document to the batch, false when there is none
    fn gather(&mut self) -> Result<bool> {
        if !self.advance()? {
            return Ok(false);
        }
        let (line, at) = (self.scanner.line(), self.scanner.position());
        let length = self.reach()?;
        let start = self.batch.len();
        self.batch.extend_from_slice(self.scanner.bytes(length));
        self.scanner.take(length);
        self.count += 1;
        self.places.push(Place {
            text: start..start + length,
            number: self.count,
            line,
            at,
        });
        Ok(true)
    }

    /// Takes the next documents from the file and parses them on several threads; none at the end of the file
    fn parse_ahead(&mut self, threads: usize) -> Batch {
        self.batch.clear();
        self.places.clear();
        let mut failed = None;
        while self.batch.len() < BATCH {
            match self.gather() {
                Ok(true) => {}
                Ok(false) => break,
                // Told after the documents before it
                Err(error) => {
                    failed = Some(error);
                    break;
                }
            }
        }
        let batch = &self.batch;
        let parse = |places: &[Place]| places.iter().map(|place| place.parse(batch)).collect::<Batch>();
        let mut documents = if threads < 2 || self.places.len() < 2 {
            parse(&self.places)
        } else {
            let share = self.places.len().div_ceil(threads);
            std::thread::scope(|scope| {
                let parts: Vec<_> = self.places.chunks(share).map(|places| scope.spawn(move || parse(places))).collect();
                parts
                    .into_iter()
                    .flat_map(|part| part.join().unwrap_or_else(|crash| std::panic::resume_unwind(crash)))
                    .collect()
            })
        };
        // A damaged document comes before what stopped the reading
        if let Some(at) = documents.iter().position(Result::is_err) {
            documents.truncate(at + 1);
        } else {
            documents.extend(failed.map(Err));
        }
        documents
    }

    /// Reads on, ahead of whoever takes the documents. An empty batch says that the file has ended.
    fn ahead(mut self, threads: usize) -> Receiver<Batch> {
        let (sender, receiver) = sync_channel(1);
        std::thread::spawn(move || {
            loop {
                let documents = self.parse_ahead(threads);
                let last = documents.last().is_none_or(Result::is_err);
                // Nobody waits for more once the other end is dropped
                if sender.send(documents).is_err() || last {
                    return;
                }
            }
        });
        receiver
    }
}

/// A document of a batch
struct Place {
    text: Range<usize>,
    /// Its number and where it starts, for errors
    number: u64,
    line: u64,
    at: u64,
}

impl Place {
    fn parse(&self, batch: &[u8]) -> Result<Map<String, Value>> {
        let text = &batch[self.text.clone()];
        let mut document = parse(text, &number::lossy(text)).map_err(|error| {
            let message = error.to_string();
            let what = message.split(" at line ").next().unwrap_or_default();
            anyhow!(
                "document {} (line {}, byte {}), line {} column {} of it: {what}",
                self.number,
                self.line,
                self.at,
                error.line(),
                error.column()
            )
        })?;
        document.values_mut().for_each(extended::plain);
        Ok(document)
    }
}

/// Parses a document. The numbers at `lossy` are given quotes first: they are kept as they are written.
fn parse(bytes: &[u8], lossy: &[Range<usize>]) -> serde_json::Result<Map<String, Value>> {
    if lossy.is_empty() {
        return serde_json::from_slice(bytes);
    }
    let mut quoted = Vec::with_capacity(bytes.len() + lossy.len() * 2);
    let mut taken = 0;
    for place in lossy {
        quoted.extend_from_slice(&bytes[taken..place.start]);
        quoted.push(b'"');
        quoted.extend_from_slice(&bytes[place.clone()]);
        quoted.push(b'"');
        taken = place.end;
    }
    quoted.extend_from_slice(&bytes[taken..]);
    serde_json::from_slice(&quoted)
}

struct Json {
    /// Here while documents are only passed over, then it moves to a thread of its own
    reading: Option<Reading>,
    parsed: Option<Receiver<Batch>>,
    ready: std::vec::IntoIter<Result<Map<String, Value>>>,
    ended: bool,
    wrapper: Option<String>,
    read: Arc<AtomicU64>,
    threads: usize,
}

impl Json {
    fn open(path: &Path, options: &Options, limit: usize) -> Result<Self> {
        let read = Arc::new(AtomicU64::new(0));
        let mut wrapper = options.get("wrapper").and_then(Value::as_str).map(str::to_string);
        let mut scanner = Scanner::new(text(path, read.clone())?);
        let first = scanner.peek()?;
        if wrapper.is_none() && first == Some(b'{') {
            // Looked at through a reader of its own, then reading starts from the beginning
            let mut look = Scanner::new(text(path, Default::default())?);
            look.peek()?;
            wrapper = wrapper_of(look, limit)?;
        }
        let mut reading = Reading::new(scanner, wrapper, limit);
        if reading.wrapper.is_some() {
            reading.enter_wrapper()?;
        } else if first == Some(b'[') {
            reading.scanner.take(1);
            reading.state = State::Array { first: true };
        }
        Ok(Self::of(reading, read))
    }

    fn of(reading: Reading, read: Arc<AtomicU64>) -> Self {
        Self {
            wrapper: reading.wrapper.clone(),
            reading: Some(reading),
            parsed: None,
            ready: Vec::new().into_iter(),
            ended: false,
            read,
            threads: std::thread::available_parallelism().map_or(1, |cores| cores.get().min(THREADS)),
        }
    }
}

impl Documents for Json {
    fn next_document(&mut self) -> Result<Option<Map<String, Value>>> {
        if self.ready.len() == 0 && !self.ended {
            if let Some(reading) = self.reading.take() {
                self.parsed = Some(reading.ahead(self.threads));
            }
            let batch = self.parsed.as_ref().and_then(|parsed| parsed.recv().ok());
            // Not the end of the file: that is said by an empty batch
            let batch = batch.ok_or_else(|| anyhow!("the thread that reads the file has crashed"))?;
            self.ended = batch.is_empty();
            self.ready = batch.into_iter();
        }
        match self.ready.next() {
            Some(Ok(document)) => Ok(Some(document)),
            Some(Err(error)) => {
                self.ended = true;
                Err(error)
            }
            None => Ok(None),
        }
    }

    fn skip_document(&mut self) -> Result<bool> {
        match &mut self.reading {
            Some(reading) => reading.skip(),
            // Parsed already
            None => Ok(self.next_document()?.is_some()),
        }
    }

    fn bytes_read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    fn options(&self) -> Options {
        self.wrapper.iter().map(|key| ("wrapper".to_string(), Value::from(key.as_str()))).collect()
    }
}
