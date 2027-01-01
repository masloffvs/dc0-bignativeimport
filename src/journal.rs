//! What an import with files has done: the files dc0 has and the rows it took. Every run of a folder goes over all of
//! it again, and without this it would upload everything twice. A line is added after every upload and every accepted
//! request, so a run may be stopped at any moment.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Upload {
        to: String,
        file: String,
        size: u64,
        modified: u64,
        #[serde(rename = "ref")]
        reference: String,
    },
    Row {
        to: String,
        row: String,
        files: String,
    },
}

/// A file as it was: another size or time makes it another one
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    /// The name of the imported folder and the path inside it
    pub file: String,
    pub size: u64,
    /// Milliseconds
    pub modified: u64,
}

pub struct Journal {
    /// Files belong to a project, rows to a table of it
    files_of: String,
    rows_of: String,
    uploads: Mutex<HashMap<Version, String>>,
    rows: Mutex<HashMap<String, String>>,
    file: Mutex<File>,
}

/// A short name for something long
pub fn digest<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    hash.finalize()[..16].iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Journal {
    /// `forget_rows`: send every row again, the files stay uploaded
    pub fn open(path: &Path, server: &str, project: &str, table: &str, forget_rows: bool) -> Result<Self> {
        let files_of = digest([server, project]);
        let rows_of = digest([server, project, table]);
        let cannot = || format!("cannot open {}", path.display());
        let mut file = OpenOptions::new().create(true).read(true).append(true).open(path).with_context(cannot)?;
        let mut uploads = HashMap::new();
        let mut rows = HashMap::new();
        let mut lines = BufReader::new(&file);
        let mut text = Vec::new();
        let mut cut = false;
        loop {
            text.clear();
            if lines.read_until(b'\n', &mut text).with_context(cannot)? == 0 {
                break;
            }
            cut = !text.ends_with(b"\n");
            // A line that a crash has cut short says nothing
            match serde_json::from_slice(&text) {
                Ok(Line::Upload {
                    to,
                    file,
                    size,
                    modified,
                    reference,
                }) if to == files_of => {
                    uploads.insert(Version { file, size, modified }, reference);
                }
                Ok(Line::Row { to, row, files }) if to == rows_of && !forget_rows => {
                    rows.insert(row, files);
                }
                _ => {}
            }
        }
        file.seek(SeekFrom::End(0))?;
        if cut {
            file.write_all(b"\n")?;
        }
        Ok(Self {
            files_of,
            rows_of,
            uploads: Mutex::new(uploads),
            rows: Mutex::new(rows),
            file: Mutex::new(file),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.uploads.lock().is_ok_and(|uploads| uploads.is_empty())
    }

    /// What dc0 answered when this file was uploaded
    pub fn uploaded(&self, version: &Version) -> Option<String> {
        self.uploads.lock().ok()?.get(version).cloned()
    }

    pub fn add_upload(&self, version: Version, reference: &str) -> Result<()> {
        self.write(&Line::Upload {
            to: self.files_of.clone(),
            file: version.file.clone(),
            size: version.size,
            modified: version.modified,
            reference: reference.to_string(),
        })?;
        if let Ok(mut uploads) = self.uploads.lock() {
            uploads.insert(version, reference.to_string());
        }
        Ok(())
    }

    /// Whether dc0 already has this row with these files
    pub fn has_row(&self, id: &str, files: &str) -> bool {
        self.rows.lock().is_ok_and(|rows| rows.get(id).is_some_and(|known| known == files))
    }

    pub fn add_row(&self, id: &str, files: &str) -> Result<()> {
        self.write(&Line::Row {
            to: self.rows_of.clone(),
            row: id.to_string(),
            files: files.to_string(),
        })
    }

    fn write(&self, line: &Line) -> Result<()> {
        let mut text = serde_json::to_vec(line)?;
        text.push(b'\n');
        let mut file = self.file.lock().map_err(|_| anyhow::anyhow!("a worker crashed"))?;
        file.write_all(&text).context("cannot write the journal of uploads")
    }
}
