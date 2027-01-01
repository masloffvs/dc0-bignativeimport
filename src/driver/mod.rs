//! A driver reads one kind of file as a stream of records of strings. Cleaning and typing are not its business.
//!
//! A new one: its file next to `csv.rs` and a line in [`DRIVERS`].

mod adminer;
mod bson;
mod csv;
pub mod documents;
pub mod folder;
mod json;

use anyhow::{Result, bail};
use serde_json::{Map, Value};
use std::path::Path;

/// Settings of a driver as they are kept in a plan. What a driver was not given it detects.
pub type Options = Map<String, Value>;

pub trait RecordSource: Send {
    /// Names of the columns, `column_N` where the file has none
    fn headers(&self) -> &[String];
    /// Fills `record`, returns false at the end of the file. None is a value the file says is missing.
    fn next_record(&mut self, record: &mut Vec<Option<String>>) -> Result<bool>;
    /// Passes over a record, returns false at the end of the file. For the records an earlier run has imported, of
    /// which there may be billions.
    fn skip_record(&mut self) -> Result<bool> {
        self.next_record(&mut Vec::new())
    }
    /// How far into the file we are, for the progress bar
    fn bytes_read(&self) -> u64;
    /// What `bytes_read` counts up to, when it is not the size of the file
    fn size(&self) -> Option<u64> {
        None
    }
    /// The settings the file was opened with, detected ones included
    fn options(&self) -> Options;
}

/// What a database says about one of its columns
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Declared {
    /// The type in lower case, as the database writes it: `int(10) unsigned`, `timestamp without time zone`
    pub kind: String,
    pub primary_key: bool,
}

/// One table of a file that holds several of them
pub struct Table {
    /// The database or schema the file puts it in, empty when it does not say
    pub context: String,
    pub name: String,
    /// The options that open exactly this table
    pub options: Options,
    pub headers: Vec<String>,
    /// For every header, what the file says about the column
    pub declared: Vec<Option<Declared>>,
    /// The first records
    pub sample: Vec<Vec<Option<String>>>,
    /// How many records the table has
    pub rows: u64,
}

/// The file, the options and how many records of every table to keep
type Survey = fn(&Path, &Options, usize) -> Result<Vec<Table>>;

pub struct Driver {
    pub name: &'static str,
    pub extensions: &'static [&'static str],
    /// The file tells a missing value from an empty text
    pub explicit_nulls: bool,
    pub open: fn(&Path, &Options) -> Result<Box<dyn RecordSource>>,
    /// Only for files with several tables: all of them with their first records, in one pass
    pub survey: Option<Survey>,
    /// Only for sources that change between runs: what a record is, whatever its position. What was imported is then
    /// remembered by record, not by position.
    pub identity: Option<Identity>,
}

/// The imported path, the options and the record
pub type Identity = fn(&Path, &Options, &[Option<String>]) -> String;

pub const DRIVERS: &[Driver] = &[csv::DRIVER, adminer::DRIVER, folder::DRIVER, json::DRIVER, bson::DRIVER];

pub fn by_name(name: &str) -> Result<&'static Driver> {
    match DRIVERS.iter().find(|driver| driver.name == name) {
        Some(driver) => Ok(driver),
        None => bail!("unknown driver \"{name}\", available: {}", names()),
    }
}

pub fn for_file(path: &Path) -> Result<&'static Driver> {
    if path.is_dir() {
        return Ok(&folder::DRIVER);
    }
    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
    let fits = |extension: &&str| name.strip_suffix(extension).is_some_and(|stem| stem.ends_with('.'));
    match DRIVERS.iter().find(|driver| driver.extensions.iter().any(fits)) {
        Some(driver) => Ok(driver),
        None => bail!("no driver for the file \"{name}\", pick one with --driver: {}", names()),
    }
}

fn names() -> String {
    DRIVERS.iter().map(|driver| driver.name).collect::<Vec<_>>().join(", ")
}
