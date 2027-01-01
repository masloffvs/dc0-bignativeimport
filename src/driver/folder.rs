//! A folder of folders, as documents are sent to be digitized: `ПТС Петров/1.jpg`, `ПТС Петров/2.jpg`, ... A record is a
//! file, or with `per=folder` a folder with all its files. A column of files holds the path inside the imported folder,
//! the import uploads the file and puts what dc0 answers in its place.

use super::{Driver, Options, RecordSource};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

pub const DRIVER: Driver = Driver {
    name: "folder",
    extensions: &[],
    explicit_nulls: false,
    open,
    survey: None,
    identity: Some(identity),
};

/// Columns `file_1`, `file_2`... of a row for a folder. More than this is not a set of pages of one document
const MAX_FILES_OF_A_ROW: usize = 100;

pub struct Folder {
    /// Inside the imported folder, with `/`; empty for the folder itself
    pub path: String,
    /// Name and size, in the order a person would read them
    pub files: Vec<(String, u64)>,
}

impl Folder {
    /// The path of one of its files inside the imported folder
    pub fn file(&self, name: &str) -> String {
        if self.path.is_empty() { name.to_string() } else { format!("{}/{name}", self.path) }
    }
}

pub struct Scan {
    /// The folders that have files
    pub folders: Vec<Folder>,
    /// Hidden files, those of the system and links, which are not imported
    pub skipped: u64,
}

/// What Windows, macOS and office programs leave in folders
fn is_litter(name: &str) -> bool {
    name.starts_with('.') || name.starts_with("~$") || name.eq_ignore_ascii_case("thumbs.db") || name.eq_ignore_ascii_case("desktop.ini") || name == "__MACOSX"
}

pub fn scan(root: &Path) -> Result<Scan> {
    if !root.is_dir() {
        bail!("{} is not a folder", root.display());
    }
    let mut folders = Vec::new();
    let mut skipped = 0;
    let mut waiting: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((directory, path)) = waiting.pop() {
        // A folder that cannot be read stops everything: documents must not be missed in silence
        let cannot = || format!("cannot read the folder {}", directory.display());
        let mut folder = Folder { path, files: Vec::new() };
        for entry in std::fs::read_dir(&directory).with_context(cannot)? {
            let entry = entry.with_context(cannot)?;
            let kind = entry.file_type().with_context(cannot)?;
            let Ok(name) = entry.file_name().into_string() else {
                bail!("the name of {} is not UTF-8, rename it", entry.path().display());
            };
            // A link could lead anywhere on this computer, and what it leads to would be uploaded
            if is_litter(&name) || kind.is_symlink() {
                skipped += 1;
            } else if kind.is_dir() {
                waiting.push((entry.path(), folder.file(&name)));
            } else {
                folder.files.push((name, entry.metadata().with_context(cannot)?.len()));
            }
        }
        if !folder.files.is_empty() {
            folder.files.sort_by(|a, b| natural(&a.0, &b.0));
            folders.push(folder);
        }
    }
    folders.sort_by(|a, b| {
        let mut left = a.path.split('/');
        let mut right = b.path.split('/');
        loop {
            match (left.next(), right.next()) {
                (Some(one), Some(other)) => match natural(one, other) {
                    Ordering::Equal => {}
                    order => return order,
                },
                (one, other) => return one.is_some().cmp(&other.is_some()),
            }
        }
    });
    Ok(Scan { folders, skipped })
}

/// `2.jpg` before `10.jpg`, the case does not matter
fn natural(a: &str, b: &str) -> Ordering {
    let pieces = |text: &str| -> Vec<(u8, usize, String)> {
        let mut result: Vec<(u8, usize, String)> = Vec::new();
        for c in text.chars().flat_map(char::to_lowercase) {
            let digit = u8::from(!c.is_ascii_digit());
            match result.last_mut() {
                Some((kind, _, piece)) if *kind == 0 && digit == 0 => piece.push(c),
                _ => result.push((digit, 0, c.to_string())),
            }
        }
        // Numbers without leading zeros: the longer one is the larger one
        for (kind, length, piece) in &mut result {
            if *kind == 0 {
                *piece = piece.trim_start_matches('0').to_string();
                *length = piece.len();
            }
        }
        result
    };
    pieces(a).cmp(&pieces(b)).then_with(|| a.cmp(b))
}

struct FolderSource {
    folders: Vec<Folder>,
    /// Columns `file_N`; none when a record is a file
    per_folder: Option<usize>,
    headers: Vec<String>,
    folder: usize,
    file: usize,
    read: u64,
    total: u64,
}

fn open(path: &Path, options: &Options) -> Result<Box<dyn RecordSource>> {
    let Scan { folders, .. } = scan(path)?;
    let per_folder = match options.get("per").and_then(Value::as_str) {
        None | Some("file") => None,
        Some("folder") => {
            let largest = || folders.iter().map(|folder| folder.files.len()).max().unwrap_or(1);
            // A plan keeps its number of columns, so that a folder with more files is noticed
            let count = options.get("files").and_then(Value::as_u64).map_or_else(largest, |count| count as usize);
            if count > MAX_FILES_OF_A_ROW {
                bail!("a folder has {count} files, too many for one row: use --per file");
            }
            Some(count)
        }
        Some(other) => bail!("\"per\" is \"file\" or \"folder\", not \"{other}\""),
    };
    let headers = match per_folder {
        None => ["folder", "path", "name", "number", "size", "file"].map(str::to_string).to_vec(),
        Some(count) => ["folder", "path", "count"]
            .into_iter()
            .map(str::to_string)
            .chain((1..=count).map(|number| format!("file_{number}")))
            .collect(),
    };
    let total = folders.iter().flat_map(|folder| &folder.files).map(|(_, size)| size).sum();
    Ok(Box::new(FolderSource {
        folders,
        per_folder,
        headers,
        folder: 0,
        file: 0,
        read: 0,
        total,
    }))
}

impl RecordSource for FolderSource {
    fn headers(&self) -> &[String] {
        &self.headers
    }

    fn next_record(&mut self, record: &mut Vec<Option<String>>) -> Result<bool> {
        let Some(folder) = self.folders.get(self.folder) else { return Ok(false) };
        record.clear();
        // The imported folder itself has no name inside it
        let name = folder.path.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_string);
        let path = (!folder.path.is_empty()).then(|| folder.path.clone());
        record.extend([name, path]);
        match self.per_folder {
            None => {
                let (name, size) = &folder.files[self.file];
                record.extend([Some(name.clone()), Some((self.file + 1).to_string()), Some(size.to_string()), Some(folder.file(name))]);
                self.read += size;
                self.file += 1;
                if self.file == folder.files.len() {
                    self.folder += 1;
                    self.file = 0;
                }
            }
            Some(count) => {
                record.push(Some(folder.files.len().to_string()));
                record.extend(folder.files.iter().map(|(name, _)| Some(folder.file(name))));
                record.resize(record.len().max(3 + count), None);
                self.read += folder.files.iter().map(|(_, size)| size).sum::<u64>();
                self.folder += 1;
            }
        }
        Ok(true)
    }

    fn bytes_read(&self) -> u64 {
        self.read
    }

    fn size(&self) -> Option<u64> {
        Some(self.total)
    }

    fn options(&self) -> Options {
        let mut options = Options::new();
        match self.per_folder {
            None => {
                options.insert("per".into(), json!("file"));
            }
            Some(count) => {
                options.insert("per".into(), json!("folder"));
                options.insert("files".into(), json!(count));
            }
        }
        options
    }
}

/// What a row is, whatever its place among the others: folders are added to and imported again. The name of the
/// imported folder keeps apart two batches with the same folders inside.
fn identity(root: &Path, options: &Options, record: &[Option<String>]) -> String {
    let root = root.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let value = |index: usize| record.get(index).and_then(Option::as_deref).unwrap_or_default();
    if options.get("per").and_then(Value::as_str) == Some("folder") {
        // A page added to the folder replaces the row of the folder
        format!("{root}/{}", value(1))
    } else {
        // The size too: another scan under the same name must not take the place of the first one
        format!("{root}/{}\0{}", value(5), value(4))
    }
}

#[cfg(test)]
mod tests;
