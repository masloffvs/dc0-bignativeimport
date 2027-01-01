//! The plan of an import: how the file is read, where the rows go and what happens to every column. It is written by
//! the detector, meant to be read and edited by a person, and the dc0 schema file is made from it.

use crate::driver::Options;
use crate::filters::Filter;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

const VERSION: u32 = 1;
/// The limit of a table in a dc0 schema file
const MAX_COLUMNS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColumnType {
    String,
    Integer,
    Number,
    Boolean,
    Datetime,
    /// A list: the value is split by `;`
    Strings,
    Json,
    /// A file of the imported folder: it is uploaded, and the row gets what dc0 answers
    File,
}

/// What to do with a value that a filter or the type refuses
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnInvalid {
    /// The whole row goes to the rejects file
    #[default]
    Reject,
    /// The value is left out of the row
    Null,
    /// The value stays as it was before the filter; only for `string` columns
    Keep,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Column {
    /// Header in the file
    pub source: String,
    /// Position in the file, from 0
    pub index: usize,
    /// Name in dc0
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ColumnType,
    /// What the detector took the column for; only a note
    pub semantic: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub filters: Vec<String>,
    #[serde(default)]
    pub on_invalid: OnInvalid,
    #[serde(default)]
    pub skip: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub driver: String,
    pub path: String,
    #[serde(default)]
    pub options: Options,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    pub project: String,
    pub table: String,
    #[serde(default)]
    pub sort_by: Vec<String>,
    /// Columns that identify a row: a newer row with the same values replaces the older one
    #[serde(default)]
    pub unique_key: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_days: Option<u32>,
    /// Columns that the `_id` of a row is made of. Empty: the file and the position of the row in it
    #[serde(default)]
    pub id_from: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub bni: u32,
    pub source: Source,
    pub target: Target,
    pub columns: Vec<Column>,
}

impl Plan {
    pub fn new(source: Source, target: Target, columns: Vec<Column>) -> Self {
        Self {
            bni: VERSION,
            source,
            target,
            columns,
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        let plan: Plan = serde_json::from_str(&text).with_context(|| format!("{} is not an import plan", path.display()))?;
        plan.validate()?;
        Ok(plan)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_json(path, &serde_json::to_value(self)?)
    }

    pub fn active(&self) -> impl Iterator<Item = &Column> {
        self.columns.iter().filter(|column| !column.skip)
    }

    /// Everything dc0 would refuse later, said before anything is sent
    pub fn validate(&self) -> Result<()> {
        if self.bni != VERSION {
            bail!("the plan has version {}, this program reads version {VERSION}", self.bni);
        }
        let project = self.target.project.trim();
        if project.is_empty() || project.chars().count() > 100 {
            bail!("the project name must have 1 to 100 characters");
        }
        if !is_table_name(&self.target.table) {
            bail!(
                "table \"{}\": use lower case Latin letters, digits and _, starting with a letter, up to 63",
                self.target.table
            );
        }
        let count = self.active().count();
        if count == 0 || count > MAX_COLUMNS {
            bail!("a table needs 1 to {MAX_COLUMNS} columns, the plan has {count}; set \"skip\": true on the rest");
        }
        let mut names = HashSet::new();
        for column in self.active() {
            let name = &column.name;
            if !is_column_name(name) {
                bail!("column \"{name}\": use Latin letters, digits and _, starting with a letter, up to 63");
            }
            if !names.insert(name.to_ascii_lowercase()) {
                bail!("column \"{name}\" is there twice (the case does not matter)");
            }
            // The value of such a column names a file of this computer to upload: only a scan of the folder may give it
            if column.kind == ColumnType::File && (self.source.driver != "folder" || !column.filters.is_empty() || !column.source.starts_with("file")) {
                bail!("column \"{name}\": \"file\" is only for the file columns of a folder, without filters");
            }
            if column.on_invalid == OnInvalid::Keep && column.kind != ColumnType::String {
                bail!("column \"{name}\": \"onInvalid\": \"keep\" works only for string columns");
            }
            for spec in &column.filters {
                Filter::parse(spec).with_context(|| format!("column \"{name}\""))?;
            }
        }
        let keys = [("sortBy", &self.target.sort_by), ("uniqueKey", &self.target.unique_key)];
        for (what, columns) in keys {
            if columns.len() > 4 {
                bail!("{what} takes up to 4 columns");
            }
            for name in columns {
                let Some(column) = self.active().find(|column| &column.name == name) else {
                    bail!("{what}: there is no column \"{name}\"")
                };
                if !column.required || matches!(column.kind, ColumnType::Strings | ColumnType::Json) {
                    bail!("{what}: column \"{name}\" must be \"required\": true and hold a single value");
                }
            }
        }
        if !self.target.unique_key.is_empty() && self.target.sort_by.iter().any(|name| !self.target.unique_key.contains(name)) {
            bail!("sortBy may only reorder the columns of uniqueKey");
        }
        for name in &self.target.id_from {
            if !self.active().any(|column| &column.name == name) {
                bail!("idFrom: there is no column \"{name}\"");
            }
        }
        Ok(())
    }

    /// The file that dc0 imports: "Import from JSON" in the panel or `apply`
    pub fn manifest(&self) -> Value {
        let columns: Vec<Value> = self
            .active()
            .map(|column| {
                let mut value = json!({ "name": column.name, "type": column.kind });
                if column.required {
                    value["required"] = Value::Bool(true);
                }
                value
            })
            .collect();
        let target = &self.target;
        let mut table = json!({ "name": target.table, "columns": columns });
        if !target.sort_by.is_empty() {
            table["sortBy"] = json!(target.sort_by);
        }
        if !target.unique_key.is_empty() {
            table["uniqueKey"] = json!(target.unique_key);
        }
        if let Some(days) = target.retention_days {
            table["retentionDays"] = json!(days);
        }
        json!({ "dc0": 1, "project": target.project.trim(), "tables": [table] })
    }
}

fn is_column_name(name: &str) -> bool {
    name.len() <= 63 && name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn is_table_name(name: &str) -> bool {
    is_column_name(name) && !name.bytes().any(|byte| byte.is_ascii_uppercase())
}

pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(value)? + "\n";
    // Written next to it and renamed: a crash or a full disk leaves the old file, not a half of the new one
    let mut next = path.as_os_str().to_owned();
    next.push(".new");
    std::fs::write(&next, text)
        .and_then(|()| std::fs::rename(&next, path))
        .with_context(|| format!("cannot write {}", path.display()))
}
