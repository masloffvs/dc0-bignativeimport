//! What files of documents have in common, JSON and BSON: a driver only reads one document after another. Which fields
//! there are and what they hold is found by reading the whole file once: a field that first appears in the last document
//! must not be lost, and a type seen in a sample only would refuse rows.
//!
//! A top level field is a column. What is inside an object or an array stays there, as JSON.

use super::{Declared, Options, RecordSource, Table};
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::Path;

/// A file read document by document. Values are plain JSON: a driver turns what its format has beyond that, such as a
/// date (an RFC 3339 string with a zone) or an id (its usual text).
pub trait Documents: Send {
    /// The next document, none at the end of the file
    fn next_document(&mut self) -> Result<Option<Map<String, Value>>>;
    /// Passes over one, false at the end of the file. Worth doing without building it: an interrupted import passes
    /// over millions
    fn skip_document(&mut self) -> Result<bool> {
        Ok(self.next_document()?.is_some())
    }
    /// How far into the file itself, before unpacking
    fn bytes_read(&self) -> u64;
    /// The settings the file was opened with, detected ones included, to be kept in the plan
    fn options(&self) -> Options {
        Options::new()
    }
}

pub type Reader = fn(&Path, &Options) -> Result<Box<dyn Documents>>;

/// A file larger than this says that it is being read, the first pass takes a while
const LARGE: u64 = 256 * 1024 * 1024;
/// The first documents are kept whole for the examples: no more of them than this much text
const SAMPLE_BYTES: usize = 32 * 1024 * 1024;
/// What a float holds without rounding
const MAX_EXACT: u64 = 1 << 53;

/// What has been seen in a field
#[derive(Default)]
struct Field {
    /// Documents where it is there and not null
    filled: u64,
    booleans: u64,
    integers: u64,
    /// Integers a float would round
    long: u64,
    floats: u64,
    dates: u64,
    texts: u64,
    nested: u64,
}

impl Field {
    fn add(&mut self, value: &Value) {
        if value.is_null() {
            return;
        }
        self.filled += 1;
        match value {
            Value::Bool(_) => self.booleans += 1,
            Value::Number(number) => match number.as_i64() {
                Some(integer) => {
                    self.integers += 1;
                    self.long += u64::from(integer.unsigned_abs() > MAX_EXACT);
                }
                // Over i64: no number column of dc0 holds its digits
                None if number.is_u64() => self.texts += 1,
                None => self.floats += 1,
            },
            Value::String(text) if is_date(text) => self.dates += 1,
            Value::String(_) => self.texts += 1,
            Value::Array(_) | Value::Object(_) => self.nested += 1,
            Value::Null => {}
        }
    }

    /// A type that holds every value seen; anything mixed is text
    fn kind(&self) -> &'static str {
        let all = |count: u64| count > 0 && count == self.filled;
        if all(self.booleans) {
            "boolean"
        } else if all(self.integers) {
            "int64"
        } else if all(self.integers + self.floats) && self.long == 0 {
            "float64"
        } else if all(self.dates) {
            "iso8601"
        } else if all(self.nested) {
            "json"
        } else {
            "string"
        }
    }
}

/// A moment with a zone, within the years dc0 takes
fn is_date(text: &str) -> bool {
    text.len() >= 20 && chrono::DateTime::parse_from_rfc3339(text).is_ok_and(|date| (1900..2299).contains(&chrono::Datelike::year(&date)))
}

/// Roughly the memory a value takes
fn weight(value: &Value) -> usize {
    const OWN: usize = 32;
    OWN + match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items.iter().map(weight).sum(),
        Value::Object(fields) => fields.iter().map(|(name, value)| name.len() + weight(value)).sum(),
        _ => 0,
    }
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

fn record_of(document: &Map<String, Value>, headers: &[String], record: &mut Vec<Option<String>>) {
    record.clear();
    let mut found = 0;
    for header in headers {
        let value = document.get(header);
        found += usize::from(value.is_some());
        record.push(value.and_then(text));
    }
    // A field the plan does not know of: one value too many refuses the row instead of losing it in silence
    if found < document.len() {
        let unknown = document.iter().find(|(name, value)| !value.is_null() && !headers.contains(name));
        if let Some((name, _)) = unknown {
            record.push(Some(name.clone()));
        }
    }
}

/// One pass over the whole file: its fields in the order they first appear, their types and the first documents
pub fn survey(path: &Path, options: &Options, sample: usize, reader: Reader) -> Result<Vec<Table>> {
    if std::fs::metadata(path)?.len() > LARGE {
        eprintln!("reading the whole file to find its fields, this takes a while...");
    }
    let mut documents = reader(path, options)?;
    let mut headers: Vec<String> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    let mut fields: Vec<Field> = Vec::new();
    let mut first: Vec<Map<String, Value>> = Vec::new();
    let mut first_bytes = 0;
    let mut rows = 0u64;
    while let Some(document) = documents.next_document()? {
        rows += 1;
        for (name, value) in &document {
            let index = match known.get(name) {
                Some(&index) => index,
                None => {
                    headers.push(name.clone());
                    fields.push(Field::default());
                    known.insert(name.clone(), headers.len() - 1);
                    headers.len() - 1
                }
            };
            fields[index].add(value);
        }
        if first.len() < sample && first_bytes < SAMPLE_BYTES {
            first_bytes += document.values().map(weight).sum::<usize>();
            first.push(document);
        }
    }
    if headers.is_empty() {
        bail!("there are no documents with fields in {}", path.display());
    }

    let declared = headers
        .iter()
        .zip(&fields)
        .map(|(name, field)| {
            Some(Declared {
                kind: field.kind().to_string(),
                // The id of a document database: there in every document, and one value
                primary_key: name == "_id" && field.filled == rows && field.nested == 0,
            })
        })
        .collect();
    let sample = first
        .iter()
        .map(|document| {
            let mut record = Vec::new();
            record_of(document, &headers, &mut record);
            record
        })
        .collect();
    let mut options = documents.options();
    options.insert("fields".into(), json!(headers));
    let file = path.file_name().and_then(|name| name.to_str()).unwrap_or("documents");
    let name = file.split('.').next().filter(|name| !name.is_empty()).unwrap_or("documents");
    Ok(vec![Table {
        context: String::new(),
        name: name.to_string(),
        options,
        headers,
        declared,
        sample,
        rows,
    }])
}

struct Records {
    documents: Box<dyn Documents>,
    headers: Vec<String>,
    options: Options,
}

impl RecordSource for Records {
    fn headers(&self) -> &[String] {
        &self.headers
    }

    fn next_record(&mut self, record: &mut Vec<Option<String>>) -> Result<bool> {
        let Some(document) = self.documents.next_document()? else { return Ok(false) };
        record_of(&document, &self.headers, record);
        Ok(true)
    }

    fn skip_record(&mut self) -> Result<bool> {
        self.documents.skip_document()
    }

    fn bytes_read(&self) -> u64 {
        self.documents.bytes_read()
    }

    fn options(&self) -> Options {
        self.options.clone()
    }
}

/// The records of a file, with the fields the plan has; without them the file is read once to find them
pub fn open(path: &Path, options: &Options, reader: Reader) -> Result<Box<dyn RecordSource>> {
    let mut options = options.clone();
    if !options.contains_key("fields")
        && let Some(table) = survey(path, &options, 0, reader)?.pop()
    {
        options = table.options;
    }
    let headers = options
        .get("fields")
        .and_then(Value::as_array)
        .map(|fields| fields.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    Ok(Box::new(Records {
        documents: reader(path, &options)?,
        headers,
        options,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lines(std::vec::IntoIter<Map<String, Value>>);

    impl Documents for Lines {
        fn next_document(&mut self) -> Result<Option<Map<String, Value>>> {
            Ok(self.0.next())
        }

        fn bytes_read(&self) -> u64 {
            0
        }
    }

    fn reader(_: &Path, _: &Options) -> Result<Box<dyn Documents>> {
        let documents = json!([
            { "_id": "a", "n": 1, "f": 1, "at": "2024-01-02T03:04:05Z", "tags": ["x"], "mixed": 1, "big": 9007199254740993_i64 },
            { "_id": "b", "n": 2, "f": 1.5, "at": null, "tags": {}, "mixed": "", "big": 0.5, "late": true },
        ]);
        let documents = documents
            .as_array()
            .unwrap()
            .iter()
            .map(|document| document.as_object().unwrap().clone())
            .collect::<Vec<_>>();
        Ok(Box::new(Lines(documents.into_iter())))
    }

    #[test]
    fn types_come_from_every_document() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let table = survey(&path, &Options::new(), 1, reader).unwrap().remove(0);
        assert_eq!(table.headers, ["_id", "n", "f", "at", "tags", "mixed", "big", "late"]);
        let kinds: Vec<&str> = table.declared.iter().flatten().map(|declared| declared.kind.as_str()).collect();
        assert_eq!(kinds, ["string", "int64", "float64", "iso8601", "json", "string", "string", "boolean"]);
        assert!(table.declared[0].as_ref().unwrap().primary_key);
        assert_eq!((table.rows, table.sample.len()), (2, 1));
        assert_eq!(table.sample[0][4].as_deref(), Some(r#"["x"]"#));
        assert_eq!(table.sample[0][7], None);
    }

    #[test]
    fn a_field_the_plan_does_not_know_makes_the_record_too_long() {
        let document = json!({ "a": "1", "c": 2, "d": null });
        let mut record = Vec::new();
        record_of(document.as_object().unwrap(), &["a".to_string(), "b".to_string()], &mut record);
        assert_eq!(record, [Some("1".to_string()), None, Some("c".to_string())]);
    }
}
