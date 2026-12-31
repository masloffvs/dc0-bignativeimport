//! What the tokens of one value of a row, or of one element of `CREATE TABLE`, mean.

use super::Declared;
use super::lexer::{Prefix, Token};

/// The value of a row. Besides literals Adminer writes a few expressions around them: `UNHEX('0a')` for binary columns,
/// `CONVERT(b'1', UNSIGNED)` for bits, `ST_GeomFromText(...)` for shapes, `decode(...)` for bytea, `'...'::type`.
pub fn evaluate(tokens: &[Token]) -> Result<Option<String>, String> {
    let mut tokens = tokens;
    // A cast of PostgreSQL
    if let Some(at) = tokens.windows(2).position(|pair| pair == [Token::Punct(b':'), Token::Punct(b':')]) {
        tokens = &tokens[..at];
    }
    // `CONV('1', 2, 10) + 0`
    if let [rest @ .., Token::Punct(b'+'), Token::Number(zero)] = tokens
        && zero == "0"
        && !rest.is_empty()
    {
        tokens = rest;
    }
    let unknown = || format!("cannot read the value {}", describe(tokens));
    Ok(Some(match tokens {
        [Token::Text(bytes, prefix)] => literal(bytes, *prefix)?,
        [Token::Number(number)] => match number.strip_prefix("0x") {
            Some(hex) => hex.to_string(),
            None => number.clone(),
        },
        [Token::Punct(sign @ (b'-' | b'+')), Token::Number(number)] => {
            format!("{}{number}", if *sign == b'-' { "-" } else { "" })
        }
        [Token::Word(word)] => match word.to_ascii_uppercase().as_str() {
            "NULL" | "DEFAULT" => return Ok(None),
            "TRUE" => "true".to_string(),
            "FALSE" => "false".to_string(),
            _ => return Err(unknown()),
        },
        [Token::Word(function), Token::Punct(b'('), arguments @ .., Token::Punct(b')')] => {
            let [Token::Text(bytes, prefix), ..] = arguments else { return Err(unknown()) };
            match function.to_ascii_uppercase().as_str() {
                "CONVERT" => literal(bytes, *prefix)?,
                "CONV" => bits(bytes)?,
                "UNHEX" | "DECODE" | "GEOMFROMTEXT" | "ST_GEOMFROMTEXT" | "STRING_TO_VECTOR" | "VEC_FROMTEXT" => literal(bytes, *prefix)?,
                _ => return Err(unknown()),
            }
        }
        _ => return Err(unknown()),
    }))
}

/// Text stays text; bytes that are not UTF-8, which only binary columns have, are written in hex
fn literal(bytes: &[u8], prefix: Prefix) -> Result<String, String> {
    if prefix == Prefix::Bits {
        return bits(bytes);
    }
    Ok(match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
    })
}

fn bits(bytes: &[u8]) -> Result<String, String> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| u64::from_str_radix(text, 2).ok())
        .map(|number| number.to_string())
        .ok_or_else(|| "cannot read a bit value".to_string())
}

/// For an error message; the values themselves are not repeated there
fn describe(tokens: &[Token]) -> String {
    match tokens.first() {
        Some(Token::Word(word)) => format!("that starts with {word}"),
        None => "that is empty".to_string(),
        _ => "of an unknown form".to_string(),
    }
}

pub enum Definition {
    Column(String, Declared),
    PrimaryKey(Vec<String>),
    Other,
}

/// One element of `CREATE TABLE (...)`: a column or a constraint
pub fn definition(tokens: &[Token]) -> Definition {
    const CONSTRAINTS: &[&str] = &[
        "PRIMARY",
        "KEY",
        "UNIQUE",
        "CONSTRAINT",
        "FOREIGN",
        "INDEX",
        "FULLTEXT",
        "SPATIAL",
        "CHECK",
        "EXCLUDE",
        "PERIOD",
        "LIKE",
    ];
    let name = match tokens.first() {
        Some(Token::Name(name)) => name.clone(),
        Some(Token::Word(word)) if !CONSTRAINTS.iter().any(|known| word.eq_ignore_ascii_case(known)) => word.clone(),
        _ => return primary_key(tokens).map_or(Definition::Other, Definition::PrimaryKey),
    };
    const ENDS: &[&str] = &[
        "DEFAULT",
        "NOT",
        "NULL",
        "COLLATE",
        "PRIMARY",
        "UNIQUE",
        "CHECK",
        "REFERENCES",
        "COMMENT",
        "AUTO_INCREMENT",
        "GENERATED",
        "AS",
        "ON",
        "CONSTRAINT",
        "IDENTITY",
    ];
    let mut kind = String::new();
    let mut depth = 0;
    for token in &tokens[1..] {
        let text = match token {
            // `character varying` is a type, `CHARACTER SET` after a type is not
            Token::Word(word) if depth == 0 && (ENDS.iter().any(|end| word.eq_ignore_ascii_case(end)) || !kind.is_empty() && word.eq_ignore_ascii_case("CHARACTER")) => break,
            Token::Word(word) => word.to_ascii_lowercase(),
            Token::Name(name) => name.clone(),
            Token::Number(number) => number.clone(),
            Token::Text(bytes, _) => format!("'{}'", String::from_utf8_lossy(bytes)),
            Token::Punct(byte) => (*byte as char).to_string(),
            Token::End | Token::Eof => break,
        };
        match token {
            Token::Punct(b'(') => depth += 1,
            Token::Punct(b')') => depth -= 1,
            Token::Word(_) | Token::Name(_) if depth == 0 && !kind.is_empty() && !kind.ends_with('.') => kind.push(' '),
            _ => {}
        }
        kind.push_str(&text);
    }
    // MariaDB has no JSON type of its own, only a check of the text
    if tokens.iter().any(|token| token.is("json_valid")) {
        kind = "json".to_string();
    }
    let primary_key = tokens.windows(2).any(|pair| pair[0].is("PRIMARY") && pair[1].is("KEY"));
    Definition::Column(name, Declared { kind, primary_key })
}

/// `PRIMARY KEY (a, b(10))`, with or without `CONSTRAINT name` before it
fn primary_key(tokens: &[Token]) -> Option<Vec<String>> {
    let at = tokens.windows(2).position(|pair| pair[0].is("PRIMARY") && pair[1].is("KEY"))?;
    let open = at + tokens[at..].iter().position(|token| *token == Token::Punct(b'('))?;
    let mut names = Vec::new();
    let mut depth = 0;
    let mut wanted = true;
    for token in &tokens[open + 1..] {
        match token {
            Token::Punct(b'(') => depth += 1,
            Token::Punct(b')') if depth == 0 => break,
            Token::Punct(b')') => depth -= 1,
            Token::Punct(b',') if depth == 0 => wanted = true,
            Token::Name(name) | Token::Word(name) if wanted && depth == 0 => {
                names.push(name.clone());
                wanted = false;
            }
            _ => {}
        }
    }
    Some(names)
}
