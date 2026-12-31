//! Looks at the headers and at a sample of the values and decides what every column is: its type and its filters.
//! A doubt is resolved towards text that stays as it is: a wrong type loses rows, a wrong filter spoils values.

use crate::driver::{self, Options, RecordSource};
use crate::filters::{self, DateOrder, Filter, date_order};
use crate::plan::{Column, ColumnType, OnInvalid, Plan, Source, Target};
use crate::text::{has_cyrillic, identifier, translit, unique, words};
use anyhow::Result;
use std::collections::HashSet;
use std::path::Path;

/// Share of the sample that must fit a type; the rest ends up in the rejects file
const TYPED: f64 = 0.99;

pub struct Settings {
    pub driver: Option<String>,
    pub options: Options,
    pub project: Option<String>,
    pub table: Option<String>,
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
}

pub fn detect(path: &Path, settings: &Settings) -> Result<Detection> {
    let driver = match &settings.driver {
        Some(name) => driver::by_name(name)?,
        None => driver::for_file(path)?,
    };
    let mut source = (driver.open)(path, &settings.options)?;
    let headers = source.headers().to_vec();
    let options = source.options();
    let samples = sample(source.as_mut(), headers.len(), settings.sample)?;
    let sampled = samples.1;
    let samples = samples.0;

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
        if let Some(note) = guess.note {
            notes.push(format!("{name}: {note}"));
        }
        if guess.semantic == "phone" {
            match (&settings.region, &region) {
                (None, Some(region)) => notes.push(format!("{name}: phones without a country code are read as {region} ones, change with --region")),
                (None, None) => notes.push(format!("{name}: phones without a country code cannot be read, set --region")),
                _ => {}
            }
        }
        let chain: Vec<Filter> = guess.filters.iter().map(|spec| Filter::parse(spec)).collect::<Result<_>>()?;
        examples.push(preview(values, &chain));
        columns.push(Column {
            source: header.clone(),
            index,
            name,
            kind: guess.kind,
            semantic: guess.semantic.to_string(),
            required: false,
            filters: guess.filters,
            on_invalid: guess.on_invalid,
            skip: false,
        });
    }
    if columns.len() > 200 {
        notes.push(format!("the file has {} columns, dc0 takes 200 in a table: the rest are skipped", columns.len()));
        for column in &mut columns[200..] {
            column.skip = true;
        }
    }

    let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or("import");
    let plan = Plan::new(
        Source {
            driver: driver.name.to_string(),
            path: path.display().to_string(),
            options,
        },
        Target {
            project: settings.project.clone().unwrap_or_else(|| "imports".to_string()),
            table: settings.table.clone().unwrap_or_else(|| identifier(stem, "import").to_ascii_lowercase()),
            sort_by: Vec::new(),
            unique_key: Vec::new(),
            retention_days: None,
            id_from: Vec::new(),
        },
        columns,
    );
    plan.validate()?;
    Ok(Detection { plan, notes, examples, sampled })
}

/// Values that are there, column by column, and how many records were looked at
fn sample(source: &mut dyn RecordSource, width: usize, limit: usize) -> Result<(Vec<Vec<String>>, usize)> {
    let mut columns = vec![Vec::new(); width];
    let mut record = Vec::new();
    let mut count = 0;
    while count < limit && source.next_record(&mut record)? {
        count += 1;
        for (column, value) in columns.iter_mut().zip(&record) {
            if !filters::is_null(value) {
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
    fn codes_stay_text() {
        assert_eq!(check("ИНН", &["7707083893"]).1, "identifier");
        assert_eq!(check("number", &["00123", "00456"]).1, "identifier");
        assert_eq!(check("order", &["12345678901234567890"]).1, "identifier");
    }
}
