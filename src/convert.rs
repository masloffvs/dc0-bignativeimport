//! A record of the file into a dc0 row. dc0 refuses a whole request for one bad row, so everything it checks
//! (apps/server/src/projects/rows.ts) is checked here first.

use crate::driver::{self, Identity, Options};
use crate::filters::Filter;
use crate::plan::{Column, ColumnType, OnInvalid, Plan};
use anyhow::{Result, anyhow};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Integers that a JSON number carries without rounding
const MAX_SAFE: i64 = (1 << 53) - 1;

struct Prepared {
    column: Column,
    filters: Vec<Filter>,
}

pub struct Converter {
    columns: Vec<Prepared>,
    width: usize,
    /// Tells apart the `_id`s of different files and tables
    seed: Vec<u8>,
    id_from: Vec<String>,
    /// An empty text is a value of its own, the driver says what is missing
    explicit_nulls: bool,
    /// What a record is, for sources that do not keep their records in place
    identity: Option<(Identity, PathBuf, Options)>,
}

pub struct Row {
    pub values: Map<String, Value>,
    /// Columns where a value was dropped or left as it was
    pub warnings: Vec<usize>,
}

impl Converter {
    /// `fingerprint` identifies the file, see `import::fingerprint`
    pub fn new(plan: &Plan, headers: &[String], fingerprint: &str) -> Result<Self> {
        let mut columns = Vec::new();
        for column in plan.active() {
            match headers.get(column.index) {
                Some(header) if header == &column.source => {}
                found => {
                    return Err(anyhow!(
                        "the file does not match the plan: column {} should be \"{}\", it is \"{}\"",
                        column.index + 1,
                        column.source,
                        found.map_or("missing", String::as_str)
                    ));
                }
            }
            let filters = column.filters.iter().map(|spec| Filter::parse(spec)).collect::<Result<_>>()?;
            columns.push(Prepared { column: column.clone(), filters });
        }
        let id_from = plan.target.id_from.clone();
        let mut seed = plan.target.table.clone().into_bytes();
        if id_from.is_empty() {
            seed.push(0);
            seed.extend_from_slice(fingerprint.as_bytes());
        }
        Ok(Self {
            columns,
            width: headers.len(),
            seed,
            id_from,
            explicit_nulls: driver::by_name(&plan.source.driver)?.explicit_nulls,
            identity: None,
        })
    }

    /// The `_id` of a row comes from what the record is instead of where it is
    pub fn identify_by(mut self, identity: Identity, path: &Path, options: &Options) -> Self {
        self.identity = Some((identity, path.to_path_buf(), options.clone()));
        self
    }

    pub fn warning_columns(&self) -> Vec<&str> {
        self.columns.iter().map(|prepared| prepared.column.name.as_str()).collect()
    }

    /// `number` is the position of the record in the file, from 0. An error says why the row cannot be imported.
    pub fn convert(&self, number: u64, record: &[Option<String>]) -> Result<Row, String> {
        let filled = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.trim().is_empty());
        if record.len() > self.width && record[self.width..].iter().any(filled) || record.len() < self.width {
            return Err(format!("expected {} fields, got {}", self.width, record.len()));
        }
        let mut values = Map::new();
        let mut warnings = Vec::new();
        for (position, Prepared { column, filters }) in self.columns.iter().enumerate() {
            let mut value = record[column.index].clone();
            let mut problem = None;
            for filter in filters {
                let Some(current) = value.take() else { break };
                let before = (column.on_invalid == OnInvalid::Keep && filter.can_fail()).then(|| current.clone());
                match filter.apply(current) {
                    Ok(next) => value = next,
                    Err(error) => {
                        value = before;
                        problem = Some(error);
                        break;
                    }
                }
            }
            let mut json = None;
            let empty_is_value = self.explicit_nulls && column.kind == ColumnType::String;
            if let Some(value) = value.filter(|value| empty_is_value || !value.is_empty()) {
                match typed(column.kind, &value) {
                    Ok(value) => json = Some(value),
                    Err(error) => problem = Some(error),
                }
            }
            if let Some(error) = problem {
                if column.on_invalid == OnInvalid::Reject {
                    return Err(format!("{}: {error}", column.name));
                }
                warnings.push(position);
            }
            match json {
                Some(json) => drop(values.insert(column.name.clone(), json)),
                None if column.required => return Err(format!("{}: is required", column.name)),
                None => {}
            }
        }
        if values.is_empty() {
            return Err("the row is empty".to_string());
        }
        values.insert("_id".to_string(), Value::from(self.id(number, record, &values)));
        Ok(Row { values, warnings })
    }

    /// The same row gets the same `_id` every time, so a request sent twice leaves one copy
    fn id(&self, number: u64, record: &[Option<String>], values: &Map<String, Value>) -> String {
        let mut hash = Sha256::new_with_prefix(&self.seed);
        if let (true, Some((identity, path, options))) = (self.id_from.is_empty(), &self.identity) {
            hash.update(identity(path, options, record).as_bytes());
        } else if self.id_from.is_empty() {
            hash.update(number.to_le_bytes());
        } else {
            for name in &self.id_from {
                hash.update([0]);
                if let Some(value) = values.get(name) {
                    hash.update(value.to_string().as_bytes());
                }
            }
        }
        const HEX: &[u8; 16] = b"0123456789abcdef";
        // Not `format!` for every byte: it is done for every row
        hash.finalize()[..16]
            .iter()
            .flat_map(|byte| [HEX[usize::from(byte >> 4)] as char, HEX[usize::from(byte & 15)] as char])
            .collect()
    }
}

fn typed(kind: ColumnType, value: &str) -> Result<Value, &'static str> {
    Ok(match kind {
        // A path inside the folder, the import puts the uploaded file in its place
        ColumnType::String | ColumnType::File => Value::from(value),
        ColumnType::Integer => {
            let number: i64 = value.parse().map_err(|_| "must be an integer of 64 bits")?;
            if number.unsigned_abs() <= MAX_SAFE as u64 {
                Value::from(number)
            } else {
                Value::from(value)
            }
        }
        ColumnType::Number => value
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or("must be a number")?,
        ColumnType::Boolean => Value::Bool(crate::filters::boolean(value).ok_or("must be true or false")?),
        ColumnType::Datetime => {
            if !is_iso(value) {
                return Err("must be an ISO 8601 date, add a \"date\" filter");
            }
            Value::from(value)
        }
        ColumnType::Strings => Value::from(value.split(';').map(str::trim).filter(|item| !item.is_empty()).collect::<Vec<_>>()),
        ColumnType::Json => match serde_json::from_str(value) {
            // A null is a missing value for dc0, and a required column would refuse it
            Ok(Value::Null) | Err(_) => return Err("must be JSON"),
            Ok(value) => value,
        },
    })
}

/// `2024-03-31`, or with a time and a zone: what dc0 accepts as a string
fn is_iso(value: &str) -> bool {
    let date_only = value.len() == 10;
    let date = value
        .get(..10)
        .is_some_and(|date| parse_day(date).is_some_and(|date| (1900..2299).contains(&chrono::Datelike::year(&date))));
    date && (date_only || chrono::DateTime::parse_from_rfc3339(value).is_ok())
}

/// As `%Y-%m-%d` of chrono reads it; the usual writing is read here, without going through a pattern for every row
fn parse_day(date: &str) -> Option<chrono::NaiveDate> {
    let bytes = date.as_bytes();
    let usual = bytes.len() == 10
        && bytes
            .iter()
            .enumerate()
            .all(|(at, byte)| if at == 4 || at == 7 { *byte == b'-' } else { byte.is_ascii_digit() });
    if !usual {
        return chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok();
    }
    chrono::NaiveDate::from_ymd_opt(date[..4].parse().ok()?, date[5..7].parse().ok()?, date[8..].parse().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Source, Target};

    fn converter(kind: ColumnType, filters: &[&str], on_invalid: OnInvalid, required: bool) -> Converter {
        converter_of("csv", kind, filters, on_invalid, required)
    }

    fn converter_of(driver: &str, kind: ColumnType, filters: &[&str], on_invalid: OnInvalid, required: bool) -> Converter {
        let column = Column {
            source: "a".into(),
            index: 0,
            name: "a".into(),
            kind,
            semantic: "x".into(),
            required,
            filters: filters.iter().map(|spec| spec.to_string()).collect(),
            on_invalid,
            skip: false,
        };
        let plan = Plan::new(
            Source {
                driver: driver.into(),
                path: "x.csv".into(),
                options: Default::default(),
            },
            Target {
                project: "p".into(),
                table: "t".into(),
                sort_by: vec![],
                unique_key: vec![],
                retention_days: None,
                id_from: vec![],
            },
            vec![column],
        );
        Converter::new(&plan, &["a".to_string()], "f").unwrap()
    }

    fn value(converter: &Converter, text: &str) -> Result<Option<Value>, String> {
        converter.convert(0, &[Some(text.to_string())]).map(|row| row.values.get("a").cloned())
    }

    #[test]
    fn what_to_do_with_bad_values() {
        let reject = converter(ColumnType::Integer, &["integer"], OnInvalid::Reject, false);
        assert!(value(&reject, "abc").is_err());
        assert_eq!(value(&reject, "7"), Ok(Some(Value::from(7))));
        assert_eq!(value(&reject, "9007199254740993"), Ok(Some(Value::from("9007199254740993"))));
        let keep = converter(ColumnType::String, &["trim", "email"], OnInvalid::Keep, false);
        assert_eq!(value(&keep, " nobody "), Ok(Some(Value::from("nobody"))));
    }

    #[test]
    fn ids_are_stable() {
        let converter = converter(ColumnType::String, &[], OnInvalid::Reject, true);
        let text = |value: &str| Some(value.to_string());
        let id = |number| converter.convert(number, &[text("x")]).unwrap().values["_id"].clone();
        assert_eq!(id(1), id(1));
        assert_ne!(id(1), id(2));
        assert!(converter.convert(0, &[text("x"), text("extra")]).is_err());
        assert!(converter.convert(0, &[text("")]).is_err());
    }

    #[test]
    fn a_database_tells_empty_from_missing() {
        let text = converter_of("adminer", ColumnType::String, &[], OnInvalid::Reject, true);
        assert_eq!(value(&text, ""), Ok(Some(Value::from(""))));
        assert_eq!(text.convert(0, &[None]).map(|row| row.values), Err("a: is required".to_string()));
        let number = converter_of("adminer", ColumnType::Integer, &[], OnInvalid::Reject, true);
        assert!(value(&number, "").is_err());
    }

    #[test]
    fn dates_without_a_filter_must_be_iso() {
        let raw = converter(ColumnType::Datetime, &[], OnInvalid::Reject, false);
        assert!(value(&raw, "31.12.2024").is_err());
        assert!(value(&raw, "2024-12-31T10:00:00+03:00").is_ok());
        assert!(value(&raw, "2024-12-31 10:00").is_err());
    }
}
