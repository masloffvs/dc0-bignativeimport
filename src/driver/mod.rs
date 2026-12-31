//! A driver reads one kind of file as a stream of records of strings. Cleaning and typing are not its business.
//!
//! A new one: its file next to `csv.rs` and a line in [`DRIVERS`].

mod csv;

use anyhow::{Result, bail};
use serde_json::{Map, Value};
use std::path::Path;

/// Settings of a driver as they are kept in a plan. What a driver was not given it detects.
pub type Options = Map<String, Value>;

pub trait RecordSource: Send {
    /// Names of the columns, `column_N` where the file has none
    fn headers(&self) -> &[String];
    /// Fills `record`, returns false at the end of the file
    fn next_record(&mut self, record: &mut Vec<String>) -> Result<bool>;
    /// How far into the file we are, for the progress bar
    fn bytes_read(&self) -> u64;
    /// The settings the file was opened with, detected ones included
    fn options(&self) -> Options;
}

pub struct Driver {
    pub name: &'static str,
    pub extensions: &'static [&'static str],
    pub open: fn(&Path, &Options) -> Result<Box<dyn RecordSource>>,
}

pub const DRIVERS: &[Driver] = &[csv::DRIVER];

pub fn by_name(name: &str) -> Result<&'static Driver> {
    match DRIVERS.iter().find(|driver| driver.name == name) {
        Some(driver) => Ok(driver),
        None => bail!("unknown driver \"{name}\", available: {}", names()),
    }
}

pub fn for_file(path: &Path) -> Result<&'static Driver> {
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
    match DRIVERS.iter().find(|driver| driver.extensions.contains(&extension.as_str())) {
        Some(driver) => Ok(driver),
        None => bail!("no driver for \".{extension}\" files, pick one with --driver: {}", names()),
    }
}

fn names() -> String {
    DRIVERS.iter().map(|driver| driver.name).collect::<Vec<_>>().join(", ")
}
