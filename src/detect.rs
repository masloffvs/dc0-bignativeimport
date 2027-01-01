//! Looks at the headers and at a sample of the values and decides what every column is: its type and its filters.
//! A doubt is resolved towards text that stays as it is: a wrong type loses rows, a wrong filter spoils values.
//! Columns of a database dump keep the types the database declares and their values are not cleaned.

use crate::driver::folder::{self, Scan};
use crate::driver::{self, Declared, Driver, Options, RecordSource, Table};
use crate::filters::{self, DateOrder, Filter, date_order};
use crate::plan::{Column, ColumnType, OnInvalid, Plan, Source, Target};
use crate::text::{has_cyrillic, identifier, translit, unique, words};
use anyhow::{Result, bail};
use std::collections::HashSet;
use std::path::Path;

/// Share of the sample that must fit a type; the rest ends up in the rejects file
const TYPED: f64 = 0.99;

pub struct Settings {
    pub driver: Option<String>,
    pub options: Options,
    pub project: Option<String>,
    pub table: Option<String>,
    /// Which table of a dump with several of them
    pub from: Option<String>,
    /// Country of phone numbers without a code; guessed when missing
    pub region: Option<String>,
    /// Offset of times without a zone
    pub timezone: String,
    pub sample: usize,
}

pub struct Detection {
    pub plan: Plan,
    /// Things a person should look at
    pub notes: Vec<String>,
    /// For every column a few values before and after the filters
    pub examples: Vec<Vec<(String, Option<String>)>>,
    pub sampled: usize,
    /// Rows of the table, known for dumps that were read to the end
    pub rows: Option<u64>,
}

/// One detection for a file, or one for every table of a dump
pub fn detect(path: &Path, settings: &Settings) -> Result<Vec<Detection>> {
    let driver = match &settings.driver {
        Some(name) => driver::by_name(name)?,
        None => driver::for_file(path)?,
    };
    if settings.options.contains_key("per") && driver.name != folder::DRIVER.name {
        bail!("--per is for folders");
    }
    if driver.name == folder::DRIVER.name {
        if settings.from.is_some() {
            bail!("--from-table is for database dumps");
        }
        return Ok(vec![of_folder(path, settings, driver)?]);
    }
    match driver.survey {
        Some(survey) => tables(path, settings, driver, survey(path, &settings.options, settings.sample)?),
        None if settings.from.is_some() => bail!("the {} driver reads one table, --from-table is for database dumps", driver.name),
        None => Ok(vec![flat(path, settings, driver)?]),
    }
}

/// A file that is one table
fn flat(path: &Path, settings: &Settings, driver: &Driver) -> Result<Detection> {
    let mut source = (driver.open)(path, &settings.options)?;
    let headers = source.headers().to_vec();
    let options = source.options();
    let (samples, sampled) = sample(source.as_mut(), headers.len(), settings.sample)?;

    let cyrillic = headers.iter().any(|header| has_cyrillic(header)) || samples.iter().flatten().take(2000).any(|value| has_cyrillic(value));
    let region = settings.region.clone().or_else(|| cyrillic.then(|| "RU".to_string()));
    let mut notes = Vec::new();
    let mut taken = HashSet::new();
    let mut columns = Vec::new();
    let mut examples = Vec::new();

    for (index, header) in headers.iter().enumerate() {
        let values = &samples[index];
        let guess = guess(header, values, region.as_deref(), &settings.timezone);
        let name = unique(identifier(header, &format!("column_{}", index + 1)), &mut taken);
        if guess.semantic == "phone" {
            match (&settings.region, &region) {
                (None, Some(region)) => notes.push(format!("{name}: phones without a country code are read as {region} ones, change with --region")),
                (None, None) => notes.push(format!("{name}: phones without a country code cannot be read, set --region")),
                _ => {}
            }
        }
        let semantic = guess.semantic.to_string();
        let (column, shown) = column(header, index, name, semantic, guess, values, &mut notes)?;
        columns.push(column);
        examples.push(shown);
    }

    let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or("import");
    let table = settings.table.clone().unwrap_or_else(|| identifier(stem, "import").to_ascii_lowercase());
    let plan = plan(path, settings, driver, options, table, columns, &mut notes)?;
    Ok(Detection {
        plan,
        notes,
        examples,
        sampled,
        rows: None,
    })
}

/// Documents over 50 MB are not read by the documents integration of dc0
const READ_BYTES: u64 = 50 * 1024 * 1024;

/// A folder of folders. Nothing is guessed: what its columns hold is known, and no value is cleaned.
fn of_folder(path: &Path, settings: &Settings, driver: &Driver) -> Result<Detection> {
    // So that "." has a name, and the plan finds the folder from elsewhere
    let path = &std::path::absolute(path)?;
    let Scan { folders, skipped } = folder::scan(path)?;
    if folders.is_empty() {
        bail!("there are no files in {}", path.display());
    }
    let mut source = (driver.open)(path, &settings.options)?;
    let headers = source.headers().to_vec();
    let options = source.options();

    let mut samples: Vec<Vec<String>> = vec![Vec::new(); headers.len()];
    let mut record = Vec::new();
    let mut records = 0u64;
    while source.next_record(&mut record)? {
        records += 1;
        for (values, value) in samples.iter_mut().zip(&record) {
            if let Some(value) = value.as_ref().filter(|_| values.len() < 3) {
                values.push(value.clone());
            }
        }
    }

    let mut columns = Vec::new();
    let mut examples = Vec::new();
    for (index, header) in headers.iter().enumerate() {
        let (kind, semantic) = match header.as_str() {
            "folder" => (ColumnType::String, "name of the folder"),
            "path" => (ColumnType::String, "path of the folder"),
            "name" => (ColumnType::String, "name of the file"),
            "number" => (ColumnType::Integer, "number of the file in its folder"),
            "count" => (ColumnType::Integer, "files in the folder"),
            "size" => (ColumnType::Integer, "bytes"),
            _ => (ColumnType::File, "the file itself"),
        };
        columns.push(Column {
            source: header.clone(),
            index,
            name: header.clone(),
            kind,
            semantic: semantic.to_string(),
            // Every row has the first of its files
            required: header == "file" || header == "file_1",
            filters: Vec::new(),
            on_invalid: OnInvalid::Reject,
            skip: false,
        });
        examples.push(samples[index].iter().map(|value| (value.clone(), Some(value.clone()))).collect());
    }

    let files: Vec<(&str, u64)> = folders.iter().flat_map(|folder| &folder.files).map(|(name, size)| (name.as_str(), *size)).collect();
    let bytes: u64 = files.iter().map(|(_, size)| size).sum();
    let mut notes = vec![format!("{} files in {} folders, {:.1} MB", files.len(), folders.len(), bytes as f64 / 1_048_576.0)];
    let loose = folders.iter().find(|folder| folder.path.is_empty()).map_or(0, |folder| folder.files.len());
    if loose > 0 && loose < files.len() {
        notes.push(format!("{loose} file(s) lie in the folder itself, not in a subfolder: their \"folder\" is empty"));
    }
    if skipped > 0 {
        notes.push(format!("{skipped} hidden or system file(s) and link(s) are not imported"));
    }
    let empty = files.iter().filter(|(_, size)| *size == 0).count();
    if empty > 0 {
        notes.push(format!("{empty} file(s) are empty and will be rejected"));
    }
    let large = files.iter().filter(|(_, size)| *size > READ_BYTES).count();
    if large > 0 {
        notes.push(format!("{large} file(s) are larger than 50 MB: the documents integration of dc0 does not read them"));
    }
    let other = files
        .iter()
        .filter(|(name, _)| {
            let extension = name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).unwrap_or_default();
            !["jpg", "jpeg", "png", "tif", "tiff", "webp", "bmp", "gif", "pdf"].contains(&extension.as_str())
        })
        .count();
    if other > 0 {
        notes.push(format!("{other} file(s) are neither pictures nor PDF, they are uploaded like the rest"));
    }
    notes.push("a run again imports only new and changed files, the \"<plan>.files.ndjson\" next to the plan remembers the rest".to_string());

    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("import");
    let table = settings.table.clone().unwrap_or_else(|| identifier(name, "documents").to_ascii_lowercase());
    let plan = plan(path, settings, driver, options, table, columns, &mut notes)?;
    plan.validate()?;
    Ok(Detection {
        plan,
        notes,
        examples,
        sampled: records as usize,
        rows: Some(records),
    })
}

fn tables(path: &Path, settings: &Settings, driver: &Driver, found: Vec<Table>) -> Result<Vec<Detection>> {
    let full = |table: &Table| {
        if table.context.is_empty() {
            table.name.clone()
        } else {
            format!("{}.{}", table.context, table.name)
        }
    };
    if found.is_empty() {
        bail!("there are no tables in {}", path.display());
    }
    // Names are given to all tables, so that one picked with --from-table is called as it would be among the others
    let mut taken = HashSet::new();
    let names: Vec<String> = found
        .iter()
        .map(|table| {
            let mut name = identifier(&table.name, "table").to_ascii_lowercase();
            if !table.context.is_empty() && taken.contains(&name) {
                name = identifier(&full(table), "table").to_ascii_lowercase();
            }
            unique(name, &mut taken)
        })
        .collect();
    let all: Vec<String> = found.iter().map(full).collect();
    let mut picked: Vec<(Table, String)> = found.into_iter().zip(names).collect();
    if let Some(from) = &settings.from {
        // The full name wins, the short one has to be the only one
        let exact = picked.iter().any(|(table, _)| &full(table) == from);
        picked.retain(|(table, _)| if exact { &full(table) == from } else { &table.name == from });
        match picked.len() {
            0 => bail!("there is no table \"{from}\" in the dump, it has: {}", all.join(", ")),
            1 => {}
            _ => bail!(
                "several tables are called \"{from}\", pick one of: {}",
                picked.iter().map(|(table, _)| full(table)).collect::<Vec<_>>().join(", ")
            ),
        }
    }
    if settings.table.is_some() && picked.len() > 1 {
        bail!("--table names one table and the dump has {}: pick one with --from-table", picked.len());
    }
    picked
        .into_iter()
        .map(|(table, name)| of_table(path, settings, driver, table, settings.table.clone().unwrap_or(name)))
        .collect()
}

fn of_table(path: &Path, settings: &Settings, driver: &Driver, table: Table, name: String) -> Result<Detection> {
    let dialect = table.options.get("dialect").and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
    let mut notes = Vec::new();
    let mut taken = HashSet::new();
    let mut columns = Vec::new();
    let mut examples = Vec::new();
    let mut key = Vec::new();

    for (index, header) in table.headers.iter().enumerate() {
        let values: Vec<String> = table.sample.iter().filter_map(|record| record[index].clone()).filter(|value| !value.is_empty()).collect();
        let declared = table.declared[index].as_ref();
        // A name dc0 takes stays as it is, applications know it
        let base = if is_name(header) {
            header.clone()
        } else {
            identifier(header, &format!("column_{}", index + 1))
        };
        let column_name = unique(base, &mut taken);
        let (guess, semantic) = match declared {
            Some(declared) => (declared_guess(declared, &values, &dialect, &settings.timezone), declared.kind.clone()),
            None => {
                // No CREATE TABLE in the dump: the type is guessed, the values are still not cleaned
                let mut guess = guess(header, &values, None, &settings.timezone);
                guess
                    .filters
                    .retain(|spec| ["date", "integer", "number", "boolean"].iter().any(|kind| spec.starts_with(kind)));
                let semantic = guess.semantic.to_string();
                (guess, semantic)
            }
        };
        let (mut column, shown) = column(header, index, column_name, semantic, guess, &values, &mut notes)?;
        if declared.is_some_and(|declared| declared.primary_key) {
            column.required = !matches!(column.kind, ColumnType::Json | ColumnType::Strings);
            key.push(column.name.clone());
        }
        columns.push(column);
        examples.push(shown);
    }

    let kept = columns.len().min(200);
    if key.iter().any(|name| !columns[..kept].iter().any(|column| &column.name == name)) {
        key.clear();
    }
    let declared = table.declared.iter().any(Option::is_some);
    if table.rows == 0 {
        notes.push("the table has no rows, only its columns are made".to_string());
    } else if key.is_empty() {
        notes.push("no primary key: rows are told apart by their place in the file, a newer dump adds them all again".to_string());
    } else {
        notes.push(format!(
            "rows are told apart by the primary key ({}); set \"uniqueKey\" to it too if a newer dump should always replace them",
            key.join(", ")
        ));
    }
    if !declared {
        notes.push("the dump has no CREATE TABLE for it, types are guessed".to_string());
    }
    let mut plan = plan(path, settings, driver, table.options, name, columns, &mut notes)?;
    plan.target.id_from = key;
    plan.validate()?;
    Ok(Detection {
        plan,
        notes,
        examples,
        sampled: table.sample.len(),
        rows: Some(table.rows),
    })
}

fn is_name(name: &str) -> bool {
    name.len() <= 63 && name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

type Examples = Vec<(String, Option<String>)>;

fn column(header: &str, index: usize, name: String, semantic: String, guess: Guess, values: &[String], notes: &mut Vec<String>) -> Result<(Column, Examples)> {
    if let Some(note) = guess.note {
        notes.push(format!("{name}: {note}"));
    }
    let chain: Vec<Filter> = guess.filters.iter().map(|spec| Filter::parse(spec)).collect::<Result<_>>()?;
    let examples = preview(values, &chain);
    let column = Column {
        source: header.to_string(),
        index,
        name,
        kind: guess.kind,
        semantic,
        required: false,
        filters: guess.filters,
        on_invalid: guess.on_invalid,
        skip: false,
    };
    Ok((column, examples))
}

fn plan(path: &Path, settings: &Settings, driver: &Driver, options: Options, table: String, mut columns: Vec<Column>, notes: &mut Vec<String>) -> Result<Plan> {
    if columns.len() > 200 {
        notes.push(format!("the file has {} columns, dc0 takes 200 in a table: the rest are skipped", columns.len()));
        for column in &mut columns[200..] {
            column.skip = true;
        }
    }
    let plan = Plan::new(
        Source {
            driver: driver.name.to_string(),
            path: path.display().to_string(),
            options,
        },
        Target {
            project: settings.project.clone().unwrap_or_else(|| "imports".to_string()),
            table,
            sort_by: Vec::new(),
            unique_key: Vec::new(),
            retention_days: None,
            id_from: Vec::new(),
        },
        columns,
    );
    plan.validate()?;
    Ok(plan)
}

/// A column whose type the database declares. The sample only has the last word where dc0 cannot hold what the type can.
fn declared_guess(declared: &Declared, values: &[String], dialect: &str, timezone: &str) -> Guess {
    let kind = &declared.kind;
    let arguments = kind.split_once('(').and_then(|(_, tail)| tail.split_once(')')).map_or("", |(arguments, _)| arguments);
    // `int(10) unsigned` -> `int`, `timestamp(6) without time zone` -> `timestamp without time zone`
    let mut depth = 0;
    let plain: String = kind
        .chars()
        .filter(|&c| {
            depth += i32::from(c == '(') - i32::from(c == ')');
            depth == 0 && c != ')'
        })
        .collect();
    let base = plain
        .split_whitespace()
        .filter(|word| !matches!(*word, "unsigned" | "signed" | "zerofill"))
        .collect::<Vec<_>>()
        .join(" ");

    let as_is = |kind: ColumnType, filters: Vec<String>, on_invalid| Guess {
        kind,
        semantic: "declared",
        filters,
        on_invalid,
        note: None,
    };
    let text = |note: Option<String>| Guess {
        note,
        ..as_is(ColumnType::String, Vec::new(), OnInvalid::Reject)
    };
    let typed = |kind: ColumnType, filters: Vec<String>, on_invalid, fits: &dyn Fn(&str) -> bool| {
        let unfit = values.iter().filter(|value| !fits(value)).count();
        if unfit as f64 > values.len() as f64 * (1.0 - TYPED) {
            let name = serde_json::to_value(kind).ok().and_then(|value| value.as_str().map(str::to_string)).unwrap_or_default();
            text(Some(format!("declared {base}, but {unfit} of the values are not a dc0 {name}: kept as text")))
        } else {
            as_is(kind, filters, on_invalid)
        }
    };
    let flag = |value: &str| filters::boolean(value).is_some();
    let integer = |value: &str| value.parse::<i64>().is_ok();
    // A float holds 15 digits for sure
    let number = |value: &str| {
        let digits = value
            .split(['e', 'E'])
            .next()
            .unwrap_or_default()
            .chars()
            .filter(char::is_ascii_digit)
            .skip_while(|&c| c == '0')
            .count();
        digits <= 15 && value.parse::<f64>().is_ok_and(f64::is_finite)
    };
    let zero_or_one = values.iter().all(|value| value == "0" || value == "1");

    match base.as_str() {
        // Seen in every document of a file, nothing is left to check
        "int64" => as_is(ColumnType::Integer, Vec::new(), OnInvalid::Reject),
        "float64" => as_is(ColumnType::Number, Vec::new(), OnInvalid::Reject),
        "iso8601" => as_is(ColumnType::Datetime, Vec::new(), OnInvalid::Reject),
        "boolean" | "bool" => typed(ColumnType::Boolean, Vec::new(), OnInvalid::Reject, &flag),
        "tinyint" if arguments == "1" && zero_or_one => as_is(ColumnType::Boolean, Vec::new(), OnInvalid::Reject),
        "bit" if (arguments.is_empty() || arguments == "1") && zero_or_one => as_is(ColumnType::Boolean, Vec::new(), OnInvalid::Reject),
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "serial" | "bigserial" | "smallserial" | "int2" | "int4" | "int8" | "year" => {
            typed(ColumnType::Integer, Vec::new(), OnInvalid::Reject, &integer)
        }
        "decimal" | "numeric" | "number" | "float" | "double" | "double precision" | "real" | "float4" | "float8" => {
            typed(ColumnType::Number, Vec::new(), OnInvalid::Reject, &number)
        }
        "date" | "datetime" | "datetime2" | "smalldatetime" | "datetimeoffset" | "timestamp" | "timestamptz" | "timestamp without time zone" | "timestamp with time zone" => {
            // Adminer exports TIMESTAMP of MySQL in UTC, other times have no zone or carry their own
            let zone = if dialect == "mysql" && base == "timestamp" { "+00:00" } else { timezone };
            let spec = if base == "date" { "date:dmy".to_string() } else { format!("date:dmy:{zone}") };
            let date = |value: &str| filters::to_iso(value, DateOrder::DayFirst, 0).is_ok();
            // `0000-00-00` of MySQL is no date at all
            let mut guess = typed(ColumnType::Datetime, vec![spec], OnInvalid::Null, &|value| date(value) || value.starts_with("0000-00-00"));
            let left_out = values.iter().filter(|value| !date(value)).count();
            if guess.kind == ColumnType::Datetime && left_out > 0 {
                guess.note = Some(format!("{left_out} of the values are not dates dc0 takes (such as 0000-00-00): they are left out"));
            }
            guess
        }
        "json" | "jsonb" => typed(ColumnType::Json, Vec::new(), OnInvalid::Null, &|value| {
            serde_json::from_str::<serde_json::Value>(value).is_ok()
        }),
        _ => text(None),
    }
}

/// Values that are there, column by column, and how many records were looked at
fn sample(source: &mut dyn RecordSource, width: usize, limit: usize) -> Result<(Vec<Vec<String>>, usize)> {
    let mut columns = vec![Vec::new(); width];
    let mut record = Vec::new();
    let mut count = 0;
    while count < limit && source.next_record(&mut record)? {
        count += 1;
        for (column, value) in columns.iter_mut().zip(record.iter().map(Option::as_deref)) {
            if let Some(value) = value.filter(|value| !filters::is_null(value)) {
                column.push(value.trim().to_string());
            }
        }
    }
    Ok((columns, count))
}

/// Up to three values, those that the filters change first
fn preview(values: &[String], chain: &[Filter]) -> Vec<(String, Option<String>)> {
    let apply = |value: &String| {
        chain
            .iter()
            .try_fold(Some(value.clone()), |value, filter| value.map_or(Ok(None), |value| filter.apply(value)))
            .ok()
            .flatten()
    };
    let mut seen = HashSet::new();
    let all: Vec<(String, Option<String>)> = values
        .iter()
        .filter(|value| seen.insert(value.as_str()))
        .take(200)
        .map(|value| (value.clone(), apply(value)))
        .collect();
    let (changed, same): (Vec<_>, Vec<_>) = all.into_iter().partition(|(before, after)| after.as_deref() != Some(before));
    changed.into_iter().chain(same).take(3).collect()
}

struct Guess {
    kind: ColumnType,
    semantic: &'static str,
    filters: Vec<String>,
    on_invalid: OnInvalid,
    note: Option<String>,
}

fn guess(header: &str, values: &[String], region: Option<&str>, timezone: &str) -> Guess {
    let words = words(header);
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    let share = |check: &dyn Fn(&str) -> bool| {
        if values.is_empty() {
            0.0
        } else {
            values.iter().filter(|value| check(value)).count() as f64 / values.len() as f64
        }
    };
    let make = |kind, semantic, extra: &[String], on_invalid| Guess {
        kind,
        semantic,
        filters: ["trim".to_string(), "nulls".to_string()].into_iter().chain(extra.iter().cloned()).collect(),
        on_invalid,
        note: None,
    };
    let text = |semantic| make(ColumnType::String, semantic, &[], OnInvalid::Reject);

    if values.is_empty() {
        let mut guess = text("empty");
        guess.note = Some("no values in the sample, kept as text".to_string());
        return guess;
    }

    // Codes look like numbers but are not: leading zeros and long runs of digits must survive
    const IDENTIFIERS: &[&str] = &[
        "id", "uid", "uuid", "guid", "code", "kod", "sku", "article", "artikul", "inn", "kpp", "ogrn", "snils", "passport", "pasport", "zip", "postcode", "postal", "indeks",
        "account", "schet", "card", "karta", "iban", "swift", "bik", "okpo", "vin", "imei",
    ];
    if has(IDENTIFIERS) {
        return text("identifier");
    }

    let email_header = has(&["email", "mail", "pochta", "emails"]) || (words.len() >= 2 && words[0] == "e" && words[1] == "mail");
    let emails = share(&|value| filters::email(value).is_ok());
    if emails >= 0.8 || (email_header && emails >= 0.5) {
        return make(ColumnType::String, "email", &["email".to_string()], OnInvalid::Keep);
    }

    // Dates before phones: `2024-01-02 10:00` also has a dozen digits and dashes
    let order = values.iter().find_map(|value| date_order(value));
    let day_order = if order == Some(DateOrder::MonthFirst) { "mdy" } else { "dmy" };
    let offset = filters::parse_offset(timezone).unwrap_or(0);
    let dates = share(&|value| filters::to_iso(value, order.unwrap_or(DateOrder::DayFirst), offset).is_ok());
    if dates >= TYPED {
        let timed = values.iter().any(|value| value.contains(':'));
        let spec = if timed { format!("date:{day_order}:{timezone}") } else { format!("date:{day_order}") };
        let mut guess = make(ColumnType::Datetime, "date", &[spec], OnInvalid::Reject);
        if order.is_none()
            && values
                .iter()
                .any(|value| !value.starts_with(|c: char| c.is_ascii_digit()) || value.find(['.', '/', '-']).is_some_and(|at| at <= 2))
        {
            guess.note = Some("day and month cannot be told apart in the sample, read as day first".to_string());
        }
        return guess;
    }

    let phone_header = words.iter().any(|word| word.contains("phone") || word.starts_with("telefon")) || has(&["tel", "mobile", "mob", "msisdn", "whatsapp", "sotovyy"]);
    let phoneish = |value: &str| {
        let digits = value.chars().filter(char::is_ascii_digit).count();
        (7..=15).contains(&digits) && value.chars().all(|c| c.is_ascii_digit() || " ()-.+".contains(c))
    };
    // Without a header only what can hardly be anything else
    let surely_phone = |value: &str| {
        let digits: String = value.chars().filter(char::is_ascii_digit).collect();
        phoneish(value) && digits.len() >= 10 && (value.starts_with('+') || value.contains('(') || (digits.len() == 11 && digits.starts_with(['7', '8'])))
    };
    if (phone_header && share(&phoneish) >= 0.5) || share(&surely_phone) >= 0.9 {
        let spec = region.map_or_else(|| "phone".to_string(), |region| format!("phone:{region}"));
        return make(ColumnType::String, "phone", &[spec], OnInvalid::Keep);
    }

    if let Some(guess) = person(&words, values) {
        return make(ColumnType::String, guess, &["spaces".to_string(), "name".to_string()], OnInvalid::Keep);
    }
    if has(&["city", "gorod", "town", "region", "oblast", "country", "strana", "district", "rayon"]) {
        return make(ColumnType::String, "place", &["spaces".to_string(), "title".to_string()], OnInvalid::Keep);
    }

    if values.iter().all(|value| value.starts_with(['{', '['])) && share(&|value| serde_json::from_str::<serde_json::Value>(value).is_ok()) >= TYPED {
        return make(ColumnType::Json, "json", &[], OnInvalid::Reject);
    }

    // `0` and `1` alone are a flag only when the header says so
    let booleans = share(&|value| filters::boolean(value).is_some()) >= TYPED;
    let digits_only = values.iter().all(|value| value == "0" || value == "1");
    let flag_header = has(&["is", "has", "flag", "active", "enabled", "aktiven", "priznak"]);
    if booleans && (!digits_only || flag_header) {
        return make(ColumnType::Boolean, "boolean", &["boolean".to_string()], OnInvalid::Reject);
    }

    let code_like = |value: &str| {
        let plain = value.trim_start_matches(['-', '+']);
        plain.bytes().all(|byte| byte.is_ascii_digit()) && (plain.len() > 1 && plain.starts_with('0') || plain.len() > 18)
    };
    if values.iter().any(|value| code_like(value)) {
        return text("identifier");
    }

    // A comma is the decimal separator when some value cannot be read with the dot, or ends in `,5` or `,25`
    let comma = values.iter().any(|value| {
        value
            .rsplit_once(',')
            .is_some_and(|(_, tail)| !tail.is_empty() && tail.len() != 3 && tail.bytes().all(|byte| byte.is_ascii_digit()))
    });
    let decimal = if comma { ',' } else { '.' };
    let numbers = share(&|value| filters::to_number(value, decimal).is_ok());
    if numbers >= TYPED {
        let whole = share(&|value| filters::to_number(value, decimal).is_ok_and(|number| !number.contains(['.', 'e', 'E']))) >= TYPED;
        let kind = if whole { ColumnType::Integer } else { ColumnType::Number };
        let semantic = if whole { "integer" } else { "number" };
        let argument = if comma { ":," } else { "" };
        return make(kind, semantic, &[format!("{semantic}{argument}")], OnInvalid::Reject);
    }

    let mut guess = text("text");
    if dates >= 0.8 || numbers >= 0.8 {
        guess.note = Some("most values are numbers or dates but not all, kept as text".to_string());
    }
    guess
}

/// Columns with names of people
fn person(words: &[String], values: &[String]) -> Option<&'static str> {
    let joined = words.join("");
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    // A name of something else
    if has(&[
        "company",
        "org",
        "organization",
        "kompaniya",
        "organizatsiya",
        "firma",
        "product",
        "item",
        "tovar",
        "file",
        "brand",
        "shop",
        "store",
        "campaign",
        "title",
        "nazvanie",
        "domain",
        "user",
        "username",
        "login",
        "nick",
        "nickname",
    ]) || joined.contains("username")
    {
        return None;
    }
    let looks = |min_words: usize| {
        let fits = values.iter().filter(|value| person_like(value, min_words)).count();
        fits as f64 >= values.len() as f64 * 0.8
    };
    if has(&["fio", "fullname"]) || (has(&["full", "polnoe"]) && has(&["name", "imya"])) {
        return looks(1).then_some("full_name");
    }
    if has(&["firstname", "imya", "given", "forename"]) || (has(&["first"]) && has(&["name"])) {
        return looks(1).then_some("first_name");
    }
    if has(&["lastname", "surname", "familiya"]) || (has(&["last", "family"]) && has(&["name"])) {
        return looks(1).then_some("last_name");
    }
    if has(&["middlename", "patronymic", "otchestvo"]) || (has(&["middle"]) && has(&["name"])) {
        return looks(1).then_some("middle_name");
    }
    if has(&[
        "name",
        "client",
        "klient",
        "customer",
        "contact",
        "kontakt",
        "sotrudnik",
        "employee",
        "manager",
        "owner",
        "person",
    ]) {
        return looks(2).then_some("full_name");
    }
    // Russian patronymics give a column of full names away whatever it is called
    let patronymic = |value: &str| {
        translit(value)
            .split(' ')
            .skip(1)
            .any(|word| ["ovich", "evich", "ovna", "evna", "ichna", "ogly", "kyzy"].iter().any(|end| word.ends_with(end)))
    };
    let full = values.iter().filter(|value| person_like(value, 2) && patronymic(value)).count();
    (full as f64 >= values.len() as f64 * 0.8).then_some("full_name")
}

fn person_like(value: &str, min_words: usize) -> bool {
    let words: Vec<&str> = value.split_whitespace().collect();
    let company = |word: &str| ["ooo", "oao", "zao", "pao", "ip", "llc", "inc", "ltd", "gmbh", "corp"].contains(&translit(word).trim_matches(['.', '"', ',']));
    (min_words..=5).contains(&words.len()) && value.chars().all(|c| c.is_alphabetic() || c.is_whitespace() || "-'’.".contains(c)) && !words.iter().any(|word| company(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(header: &str, values: &[&str]) -> (ColumnType, &'static str, Vec<String>) {
        let values: Vec<String> = values.iter().map(|value| value.to_string()).collect();
        let guess = guess(header, &values, Some("RU"), "+03:00");
        (guess.kind, guess.semantic, guess.filters)
    }

    #[test]
    fn people_and_contacts() {
        assert_eq!(check("ФИО", &["иванов иван", "ПЕТРОВ ПЕТР"]).1, "full_name");
        assert_eq!(check("Имя", &["иван", "анна"]).1, "first_name");
        assert_eq!(check("column_1", &["Иванов Иван Иванович"]).1, "full_name");
        assert_eq!(check("Телефон", &["8 916 123-45-67"]).1, "phone");
        assert_eq!(check("contact", &["+7 (916) 123-45-67"]).1, "phone");
        assert_eq!(check("E-mail", &["a@b.ru"]).1, "email");
        assert_eq!(check("Company name", &["acme trading"]).1, "text");
        assert_eq!(check("username", &["john smith"]).1, "text");
    }

    #[test]
    fn types() {
        assert_eq!(check("amount", &["1 234,50", "10"]).0, ColumnType::Number);
        assert_eq!(check("amount", &["1 234,50", "10"]).2.last().unwrap(), "number:,");
        assert_eq!(check("count", &["1", "25", "1,000"]).0, ColumnType::Integer);
        assert_eq!(check("created", &["2024-01-02 10:00"]).2.last().unwrap(), "date:dmy:+03:00");
        assert_eq!(check("active", &["1", "0"]).0, ColumnType::Boolean);
        assert_eq!(check("items", &["1", "0"]).0, ColumnType::Integer);
        assert_eq!(check("subscribed", &["да", "нет"]).0, ColumnType::Boolean);
        assert_eq!(check("payload", &["{\"a\":1}"]).0, ColumnType::Json);
    }

    #[test]
    fn declared_types() {
        let check = |kind: &str, values: &[&str]| {
            let values: Vec<String> = values.iter().map(|value| value.to_string()).collect();
            let declared = Declared {
                kind: kind.to_string(),
                primary_key: false,
            };
            let guess = declared_guess(&declared, &values, "mysql", "+03:00");
            (guess.kind, guess.filters.join(" "))
        };
        assert_eq!(check("tinyint(1)", &["1", "0"]).0, ColumnType::Boolean);
        assert_eq!(check("tinyint(1)", &["2", "0"]).0, ColumnType::Integer);
        assert_eq!(check("bigint(20) unsigned", &["1"]).0, ColumnType::Integer);
        assert_eq!(check("bigint(20) unsigned", &["18446744073709551615"]).0, ColumnType::String);
        assert_eq!(check("decimal(10,2)", &["12.50"]).0, ColumnType::Number);
        assert_eq!(check("decimal(30,18)", &["0.123456789012345678"]).0, ColumnType::String);
        assert_eq!(check("varchar(20)", &["12"]), (ColumnType::String, String::new()));
        assert_eq!(check("timestamp", &[]), (ColumnType::Datetime, "date:dmy:+00:00".to_string()));
        assert_eq!(check("datetime(6)", &["0000-00-00 00:00:00"]), (ColumnType::Datetime, "date:dmy:+03:00".to_string()));
        assert_eq!(check("timestamp(6) with time zone", &["2024-01-02 10:00:00.5+03"]).0, ColumnType::Datetime);
        assert_eq!(check("date", &["infinity"]).0, ColumnType::String);
        assert_eq!(check("integer[]", &["{1,2}"]).0, ColumnType::String);
        assert_eq!(check("jsonb", &["{\"a\":1}"]).0, ColumnType::Json);
    }

    #[test]
    fn codes_stay_text() {
        assert_eq!(check("ИНН", &["7707083893"]).1, "identifier");
        assert_eq!(check("number", &["00123", "00456"]).1, "identifier");
        assert_eq!(check("order", &["12345678901234567890"]).1, "identifier");
    }
}
