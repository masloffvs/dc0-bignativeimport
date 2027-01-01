//! SQL dumps of Adminer: MySQL and MariaDB, PostgreSQL, SQLite, MS SQL, plain or gzipped. One dump holds many tables, a
//! plan reads one of them. Options: `table` (as `schema.table` when the dump names a database or a schema), `dialect`
//! (`mysql`, `postgresql`, `sqlite`, `mssql`; detected from the title of the dump when missing).
//!
//! Rows come from `INSERT` statements, types and primary keys from `CREATE TABLE`; everything else is skipped.

mod lexer;
mod values;

use super::{Declared, Driver, Options, RecordSource, Table};
use anyhow::{Context, Result, anyhow, bail};
use flate2::read::MultiGzDecoder;
use lexer::{Dialect, Item, Lexer, Token};
use serde_json::Value;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub const DRIVER: Driver = Driver {
    name: "adminer",
    extensions: &["sql", "sql.gz"],
    explicit_nulls: true,
    open,
    survey: Some(survey),
    identity: None,
};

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

fn lexer(path: &Path, options: &Options, read: Arc<AtomicU64>) -> Result<Lexer> {
    let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut magic = [0; 2];
    let gzipped = file.read_exact(&mut magic).is_ok() && magic == [0x1f, 0x8b];
    file.seek(SeekFrom::Start(0))?;
    let counting = BufReader::with_capacity(1 << 16, Counting { file, read });
    // Adminer compresses a dump in pieces, one gzip member after another
    let reader: Box<dyn Read + Send> = if gzipped { Box::new(MultiGzDecoder::new(counting)) } else { Box::new(counting) };
    let dialect = match options.get("dialect").and_then(Value::as_str) {
        Some(name) => Some(Dialect::parse(name).ok_or_else(|| anyhow!("unknown dialect \"{name}\": mysql, postgresql, sqlite or mssql"))?),
        None => None,
    };
    Ok(Lexer::new(reader, dialect)?)
}

#[derive(Default)]
struct Found {
    /// The database or schema the dump names, empty when it names none
    context: String,
    name: String,
    /// Columns of `CREATE TABLE`
    columns: Vec<(String, Declared)>,
    /// Columns that the rows come with: those of the first `INSERT`
    inserted: Vec<String>,
}

impl Found {
    fn key(&self) -> String {
        if self.context.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.context, self.name)
        }
    }

    fn headers(&self) -> Vec<String> {
        if self.inserted.is_empty() {
            self.columns.iter().map(|(name, _)| name.clone()).collect()
        } else {
            self.inserted.clone()
        }
    }

    fn declared(&self) -> Vec<Option<Declared>> {
        let find = |header: &String| self.columns.iter().find(|(name, _)| name == header).map(|(_, declared)| declared.clone());
        self.headers().iter().map(find).collect()
    }
}

/// A name as a statement writes it
struct TableName {
    context: String,
    name: String,
    /// The statement itself names the database or schema
    qualified: bool,
    /// The token after the name
    next: Token,
}

/// The `INSERT` whose rows are being read
struct Insert {
    table: usize,
    columns: Vec<String>,
}

struct Dump {
    lexer: Lexer,
    database: String,
    schema: String,
    tables: Vec<Found>,
    insert: Option<Insert>,
    /// Tokens of one value, kept to not allocate them again
    value: Vec<Token>,
}

impl Dump {
    fn new(lexer: Lexer) -> Self {
        Self {
            lexer,
            database: String::new(),
            schema: String::new(),
            tables: Vec::new(),
            insert: None,
            value: Vec::new(),
        }
    }

    fn token(&mut self) -> Result<Token> {
        self.lexer.token().with_context(|| format!("line {}", self.lexer.line()))
    }

    fn fail<T>(&self, what: impl std::fmt::Display) -> Result<T> {
        bail!("line {}: {what}", self.lexer.line())
    }

    /// Reads statements up to the rows of the next `INSERT`, false at the end of the dump
    fn next_insert(&mut self) -> Result<bool> {
        loop {
            let item = self.lexer.item().with_context(|| format!("line {}", self.lexer.line()))?;
            let first = match item {
                Item::Command(line) => {
                    self.command(&line);
                    continue;
                }
                Item::Token(Token::Eof) => return Ok(false),
                Item::Token(Token::End) => continue,
                Item::Token(token) => token,
            };
            let Token::Word(word) = &first else {
                self.skip_statement()?;
                continue;
            };
            match word.to_ascii_uppercase().as_str() {
                "INSERT" | "REPLACE" => {
                    if self.start_insert()? {
                        return Ok(true);
                    }
                }
                "CREATE" => self.create()?,
                "USE" => {
                    if let Token::Name(name) | Token::Word(name) = self.token()? {
                        self.database = name;
                    }
                    self.skip_statement()?;
                }
                "SET" => self.set()?,
                "COPY" => return self.fail("COPY is not how Adminer writes rows, export the dump with Adminer"),
                _ => self.skip_statement()?,
            }
        }
    }

    /// `\connect "shop"` of a PostgreSQL dump
    fn command(&mut self, line: &str) {
        if let Some(name) = line.strip_prefix("connect ") {
            self.database = name.trim().trim_end_matches(';').trim_matches('"').replace("\"\"", "\"");
            self.schema.clear();
        }
    }

    fn set(&mut self) -> Result<()> {
        let token = self.token()?;
        if token.is("search_path") {
            let mut token = self.token()?;
            if token.is("TO") || token == Token::Punct(b'=') {
                token = self.token()?;
            }
            if let Token::Name(name) | Token::Word(name) = token {
                self.schema = name;
            }
        }
        if token != Token::End {
            self.skip_statement()?;
        }
        Ok(())
    }

    fn skip_statement(&mut self) -> Result<()> {
        while !matches!(self.token()?, Token::End | Token::Eof) {}
        Ok(())
    }

    /// `a`, `"public"."a"`, `[dbo].[a]`
    fn table_name(&mut self, mut token: Token) -> Result<TableName> {
        let mut parts = Vec::new();
        loop {
            match token {
                Token::Name(name) | Token::Word(name) => parts.push(name),
                _ => return self.fail("expected the name of a table"),
            }
            token = self.token()?;
            if token != Token::Punct(b'.') {
                break;
            }
            token = self.token()?;
        }
        let name = parts.pop().unwrap_or_default();
        let qualified = !parts.is_empty();
        let context = if qualified {
            parts.join(".")
        } else if self.schema.is_empty() {
            self.database.clone()
        } else {
            self.schema.clone()
        };
        Ok(TableName {
            context,
            name,
            qualified,
            next: token,
        })
    }

    fn position(&self, context: &str, name: &str) -> Option<usize> {
        self.tables.iter().position(|table| table.context == context && table.name == name)
    }

    fn table(&mut self, context: String, name: String) -> usize {
        self.position(&context, &name).unwrap_or_else(|| {
            self.tables.push(Found {
                context,
                name,
                ..Found::default()
            });
            self.tables.len() - 1
        })
    }

    fn create(&mut self) -> Result<()> {
        // Words such as `TEMPORARY` or `DEFINER=...` may stand before what is created
        let mut view = false;
        for _ in 0..20 {
            let token = self.token()?;
            match &token {
                Token::End | Token::Eof => return Ok(()),
                token if token.is("TABLE") => break,
                token if token.is("VIEW") => {
                    view = true;
                    break;
                }
                token if ["PROCEDURE", "FUNCTION", "TRIGGER", "EVENT", "INDEX"].iter().any(|word| token.is(word)) => {
                    return self.skip_statement();
                }
                _ => {}
            }
        }
        let mut token = self.token()?;
        while ["IF", "NOT", "EXISTS"].iter().any(|word| token.is(word)) {
            token = self.token()?;
        }
        let TableName { context, name, next, .. } = self.table_name(token)?;
        if view {
            // Adminer writes a table in place of every view first, so that views may use each other: it holds nothing
            if let Some(at) = self.position(&context, &name).filter(|&at| self.tables[at].inserted.is_empty()) {
                self.tables.remove(at);
            }
        } else if next == Token::Punct(b'(') {
            let columns = self.columns()?;
            let at = self.table(context, name);
            self.tables[at].columns = columns;
        }
        if matches!(next, Token::End | Token::Eof) {
            return Ok(());
        }
        self.skip_statement()
    }

    /// The part of `CREATE TABLE` between the parentheses
    fn columns(&mut self) -> Result<Vec<(String, Declared)>> {
        let mut columns: Vec<(String, Declared)> = Vec::new();
        let mut primary = Vec::new();
        let mut element = Vec::new();
        let mut depth = 0;
        loop {
            let token = self.token()?;
            match token {
                Token::Punct(b'(') => depth += 1,
                Token::Punct(b')') if depth > 0 => depth -= 1,
                Token::Punct(b',' | b')') if depth == 0 => {
                    match values::definition(&element) {
                        values::Definition::Column(name, declared) => columns.push((name, declared)),
                        values::Definition::PrimaryKey(names) => primary = names,
                        values::Definition::Other => {}
                    }
                    element.clear();
                    if token == Token::Punct(b')') {
                        break;
                    }
                    continue;
                }
                Token::End | Token::Eof => return self.fail("CREATE TABLE is cut short"),
                _ => {}
            }
            element.push(token);
        }
        for (name, declared) in &mut columns {
            declared.primary_key |= primary.iter().any(|key: &String| key.eq_ignore_ascii_case(name));
        }
        Ok(columns)
    }

    /// From after `INSERT` to the first row
    fn start_insert(&mut self) -> Result<bool> {
        let mut token = self.token()?;
        while ["IGNORE", "INTO", "OR", "REPLACE"].iter().any(|word| token.is(word)) {
            token = self.token()?;
        }
        let TableName {
            context,
            name,
            qualified,
            next: mut token,
        } = self.table_name(token)?;
        // Adminer 4 creates `"public"."a"` in PostgreSQL and then inserts into `"a"`
        let created = || self.tables.iter().rposition(|table| table.name == name && !table.columns.is_empty());
        let at = match self.position(&context, &name) {
            Some(at) => at,
            None => match created().filter(|_| !qualified) {
                Some(at) => at,
                None => self.table(context, name),
            },
        };
        let mut columns = Vec::new();
        if token == Token::Punct(b'(') {
            loop {
                match self.token()? {
                    Token::Name(name) | Token::Word(name) => columns.push(name),
                    Token::Punct(b',') => {}
                    Token::Punct(b')') => break,
                    _ => return self.fail("cannot read the columns of INSERT"),
                }
            }
            token = self.token()?;
        }
        // `OVERRIDING SYSTEM VALUE`
        while ["OVERRIDING", "SYSTEM", "USER", "VALUE"].iter().any(|word| token.is(word)) {
            token = self.token()?;
        }
        if !token.is("VALUES") {
            // `INSERT ... SELECT` holds no rows
            if token != Token::End {
                self.skip_statement()?;
            }
            return Ok(false);
        }
        if columns.is_empty() {
            columns = self.tables[at].columns.iter().map(|(name, _)| name.clone()).collect();
            if columns.is_empty() {
                return self.fail(format!("INSERT into \"{}\" names no columns and the dump has no CREATE TABLE for it", self.tables[at].name));
            }
        }
        if self.tables[at].inserted.is_empty() {
            self.tables[at].inserted = columns.clone();
        }
        self.insert = Some(Insert { table: at, columns });
        Ok(true)
    }

    /// The next `(...)` of the current `INSERT`, false when it has no more
    fn next_row(&mut self, row: &mut Vec<Option<String>>) -> Result<bool> {
        row.clear();
        if self.insert.is_none() {
            return Ok(false);
        }
        match self.token()? {
            Token::Punct(b'(') => {}
            Token::Punct(b',') => {
                if self.token()? != Token::Punct(b'(') {
                    return self.fail("expected a row");
                }
            }
            Token::End | Token::Eof => {
                self.insert = None;
                return Ok(false);
            }
            // `ON DUPLICATE KEY UPDATE ...`
            _ => {
                self.skip_statement()?;
                self.insert = None;
                return Ok(false);
            }
        }
        let mut value = std::mem::take(&mut self.value);
        let mut depth = 0;
        loop {
            let token = self.token()?;
            match token {
                Token::Punct(b'(') => depth += 1,
                Token::Punct(b')') if depth > 0 => depth -= 1,
                Token::Punct(b',' | b')') if depth == 0 => {
                    match values::evaluate(&value) {
                        Ok(evaluated) => row.push(evaluated),
                        Err(error) => return self.fail(error),
                    }
                    value.clear();
                    if token == Token::Punct(b')') {
                        break;
                    }
                    continue;
                }
                Token::End | Token::Eof => return self.fail("a row is cut short"),
                _ => {}
            }
            value.push(token);
        }
        self.value = value;
        let columns = self.insert.as_ref().map_or(0, |insert| insert.columns.len());
        if row.len() != columns {
            return self.fail(format!("a row has {} values for {columns} columns", row.len()));
        }
        Ok(true)
    }
}

fn survey(path: &Path, options: &Options, sample: usize) -> Result<Vec<Table>> {
    let lexer = lexer(path, options, Arc::default())?;
    let dialect = lexer.dialect;
    let mut dump = Dump::new(lexer);
    let mut samples: Vec<(u64, Vec<Vec<Option<String>>>)> = Vec::new();
    let mut row = Vec::new();
    // Tables only move when a stand-in of a view is dropped, and those have no rows: rows are counted by name
    let mut keys: Vec<String> = Vec::new();
    while dump.next_insert()? {
        let Some(insert) = &dump.insert else { continue };
        let found = &dump.tables[insert.table];
        let key = found.key();
        let order = order(&found.inserted, &insert.columns).with_context(|| format!("table \"{key}\""))?;
        let at = keys.iter().position(|known| *known == key).unwrap_or_else(|| {
            keys.push(key);
            samples.push(Default::default());
            keys.len() - 1
        });
        while dump.next_row(&mut row)? {
            let (rows, records) = &mut samples[at];
            *rows += 1;
            if records.len() < sample {
                records.push(reorder(&mut row, &order));
            }
        }
    }
    let tables = dump.tables.iter().map(|found| {
        let key = found.key();
        let at = keys.iter().position(|known| *known == key);
        let (rows, records) = at.map(|at| std::mem::take(&mut samples[at])).unwrap_or_default();
        Table {
            headers: found.headers(),
            declared: found.declared(),
            sample: records,
            rows,
            options: table_options(dialect, &key),
            context: found.context.clone(),
            name: found.name.clone(),
        }
    });
    Ok(tables.collect())
}

fn table_options(dialect: Dialect, table: &str) -> Options {
    Options::from_iter([("dialect".to_string(), Value::from(dialect.name())), ("table".to_string(), Value::from(table))])
}

/// For every header the position of its value in a row of an `INSERT` with these columns; none when nothing moves
fn order(headers: &[String], columns: &[String]) -> Result<Option<Vec<Option<usize>>>> {
    if headers == columns {
        return Ok(None);
    }
    if let Some(unknown) = columns.iter().find(|column| !headers.contains(column)) {
        bail!("a later INSERT has the column \"{unknown}\" that the first one had not");
    }
    Ok(Some(headers.iter().map(|header| columns.iter().position(|column| column == header)).collect()))
}

fn reorder(row: &mut Vec<Option<String>>, order: &Option<Vec<Option<usize>>>) -> Vec<Option<String>> {
    match order {
        None => std::mem::take(row),
        Some(order) => order.iter().map(|at| at.and_then(|at| row[at].take())).collect(),
    }
}

struct DumpSource {
    dump: Dump,
    /// The `table` option
    table: String,
    headers: Vec<String>,
    order: Option<Vec<Option<usize>>>,
    row: Vec<Option<String>>,
    read: Arc<AtomicU64>,
    ended: bool,
}

impl DumpSource {
    /// Reads up to the rows of the next `INSERT` into our table
    fn next_insert(&mut self) -> Result<bool> {
        while self.dump.next_insert()? {
            let Some(insert) = &self.dump.insert else { continue };
            if self.dump.tables[insert.table].key() == self.table {
                if self.headers.is_empty() {
                    self.headers = insert.columns.clone();
                }
                self.order = order(&self.headers, &insert.columns)?;
                return Ok(true);
            }
            let mut skipped = Vec::new();
            while self.dump.next_row(&mut skipped)? {}
        }
        self.ended = true;
        Ok(false)
    }
}

fn open(path: &Path, options: &Options) -> Result<Box<dyn RecordSource>> {
    let Some(table) = options.get("table").and_then(Value::as_str) else {
        bail!("the plan does not say which table of the dump to read: set \"table\" in the options of its source");
    };
    let read = Arc::new(AtomicU64::new(0));
    let mut source = DumpSource {
        dump: Dump::new(lexer(path, options, read.clone())?),
        table: table.to_string(),
        headers: Vec::new(),
        order: None,
        row: Vec::new(),
        read,
        ended: false,
    };
    if !source.next_insert()? {
        let found = source.dump.tables.iter().find(|found| found.key() == table);
        source.headers = found.ok_or_else(|| anyhow!("there is no table \"{table}\" in the dump"))?.headers();
    }
    Ok(Box::new(source))
}

impl RecordSource for DumpSource {
    fn headers(&self) -> &[String] {
        &self.headers
    }

    fn next_record(&mut self, record: &mut Vec<Option<String>>) -> Result<bool> {
        while !self.ended {
            if self.dump.next_row(&mut self.row)? {
                *record = reorder(&mut self.row, &self.order);
                return Ok(true);
            }
            self.next_insert()?;
        }
        Ok(false)
    }

    fn bytes_read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    fn options(&self) -> Options {
        table_options(self.dump.lexer.dialect, &self.table)
    }
}

#[cfg(test)]
mod tests;
