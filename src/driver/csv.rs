//! CSV and its relatives. Options: `delimiter` (one character or `tab`), `encoding` (a WHATWG label such as
//! `windows-1251`), `header` (bool). Each is detected from the start of the file when missing.

use super::{Driver, Options, RecordSource};
use anyhow::{Context, Result, anyhow, bail};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1251, WINDOWS_1252};
use encoding_rs_io::{DecodeReaderBytes, DecodeReaderBytesBuilder};
use serde_json::Value;
use std::cell::Cell;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub const DRIVER: Driver = Driver {
    name: "csv",
    extensions: &["csv", "tsv", "txt", "psv"],
    explicit_nulls: false,
    open,
    survey: None,
};

const HEAD_BYTES: u64 = 1024 * 1024;

struct Counting {
    file: File,
    read: Arc<AtomicU64>,
}

impl Read for Counting {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.file.read(buffer)?;
        self.read.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

struct CsvSource {
    reader: ::csv::Reader<DecodeReaderBytes<BufReader<Counting>, Vec<u8>>>,
    record: ::csv::StringRecord,
    headers: Vec<String>,
    read: Arc<AtomicU64>,
    delimiter: u8,
    encoding: &'static Encoding,
    header: bool,
}

fn open(path: &Path, options: &Options) -> Result<Box<dyn RecordSource>> {
    let open_file = || File::open(path).with_context(|| format!("cannot open {}", path.display()));
    let mut head = Vec::new();
    open_file()?.take(HEAD_BYTES).read_to_end(&mut head)?;

    let encoding = match options.get("encoding").and_then(Value::as_str) {
        Some(label) => Encoding::for_label(label.as_bytes()).ok_or_else(|| anyhow!("unknown encoding \"{label}\""))?,
        None => detect_encoding(&head),
    };
    let (text, _) = encoding.decode_with_bom_removal(&head);
    let delimiter = match options.get("delimiter").and_then(Value::as_str) {
        Some("tab" | "\\t") => b'\t',
        Some(value) if value.len() == 1 => value.as_bytes()[0],
        Some(value) => bail!("the delimiter must be one ASCII character or \"tab\", not \"{value}\""),
        None => detect_delimiter(&text),
    };
    let first = first_record(&text, delimiter);
    let header = options.get("header").and_then(Value::as_bool).unwrap_or_else(|| looks_like_header(&first));

    let read = Arc::new(AtomicU64::new(0));
    let counting = Counting {
        file: open_file()?,
        read: read.clone(),
    };
    let decoded = DecodeReaderBytesBuilder::new()
        .encoding(Some(encoding))
        .bom_override(true)
        .strip_bom(true)
        .build_with_buffer(BufReader::with_capacity(1 << 16, counting), vec![0; 1 << 16])?;
    let mut reader = ::csv::ReaderBuilder::new().delimiter(delimiter).has_headers(false).flexible(true).from_reader(decoded);

    let headers = if header {
        let mut record = ::csv::StringRecord::new();
        if !reader.read_record(&mut record)? {
            bail!("the file is empty");
        }
        record
            .iter()
            .enumerate()
            .map(|(index, name)| if name.trim().is_empty() { column(index) } else { name.trim().to_string() })
            .collect()
    } else {
        (0..first.len()).map(column).collect()
    };
    Ok(Box::new(CsvSource {
        reader,
        record: ::csv::StringRecord::new(),
        headers,
        read,
        delimiter,
        encoding,
        header,
    }))
}

fn column(index: usize) -> String {
    format!("column_{}", index + 1)
}

impl RecordSource for CsvSource {
    fn headers(&self) -> &[String] {
        &self.headers
    }

    fn next_record(&mut self, record: &mut Vec<Option<String>>) -> Result<bool> {
        if !self.reader.read_record(&mut self.record)? {
            return Ok(false);
        }
        record.clear();
        record.extend(self.record.iter().map(|value| Some(value.to_string())));
        Ok(true)
    }

    fn bytes_read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    fn options(&self) -> Options {
        let delimiter = if self.delimiter == b'\t' {
            "tab".to_string()
        } else {
            (self.delimiter as char).to_string()
        };
        Options::from_iter([
            ("delimiter".to_string(), Value::from(delimiter)),
            ("encoding".to_string(), Value::from(self.encoding.name().to_ascii_lowercase())),
            ("header".to_string(), Value::from(self.header)),
        ])
    }
}

fn detect_encoding(head: &[u8]) -> &'static Encoding {
    if head.starts_with(&[0xef, 0xbb, 0xbf]) {
        return UTF_8;
    }
    if head.starts_with(&[0xff, 0xfe]) {
        return UTF_16LE;
    }
    if head.starts_with(&[0xfe, 0xff]) {
        return UTF_16BE;
    }
    match std::str::from_utf8(head) {
        Ok(_) => UTF_8,
        // The head may end in the middle of a character
        Err(error) if error.error_len().is_none() => UTF_8,
        Err(_) => {
            // Cyrillic words are runs of high bytes, accented Latin letters stand alone among ASCII ones
            let high = Cell::new(0usize);
            let paired = head
                .windows(2)
                .filter(|pair| pair[0] >= 0x80)
                .inspect(|_| high.set(high.get() + 1))
                .filter(|pair| pair[1] >= 0x80)
                .count();
            if paired * 2 > high.get() { WINDOWS_1251 } else { WINDOWS_1252 }
        }
    }
}

/// The candidate that splits the first records into the same number of fields
fn detect_delimiter(text: &str) -> u8 {
    let mut best = (b',', 0usize, 0usize);
    for delimiter in *b",;\t|" {
        let mut reader = ::csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes());
        let counts: Vec<usize> = reader.records().take(100).map_while(Result::ok).map(|record| record.len()).collect();
        let Some(&fields) = counts.first() else { continue };
        if fields < 2 {
            continue;
        }
        let same = counts.iter().filter(|&&count| count == fields).count() * 1000 / counts.len();
        if (same, fields) > (best.1, best.2) {
            best = (delimiter, same, fields);
        }
    }
    best.0
}

fn first_record(text: &str, delimiter: u8) -> Vec<String> {
    let mut reader = ::csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    reader
        .records()
        .next()
        .and_then(Result::ok)
        .map(|record| record.iter().map(str::to_string).collect())
        .unwrap_or_default()
}

/// A header names things, it has no numbers, dates, addresses or phones
fn looks_like_header(first: &[String]) -> bool {
    !first.iter().any(|cell| {
        let cell = cell.trim();
        let digits = cell.chars().filter(char::is_ascii_digit).count();
        !cell.is_empty() && (cell.contains('@') || cell.chars().all(|c| !c.is_alphabetic()) && digits > 0)
    })
}
