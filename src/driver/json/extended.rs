//! MongoDB Extended JSON into plain values, canonical, relaxed and the older forms. The BSON driver gives the same values
//! for the same data. Only an object of exactly such a shape is taken for one: any other object with a `$` key is the
//! user's own and stays as it is.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value};
use std::fmt::Write;

/// Turns everything of this kind in a value, at any depth
pub fn plain(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(plain),
        Value::Object(object) => {
            object.values_mut().for_each(plain);
            if object.len() <= 2
                && object.keys().next().is_some_and(|key| key.starts_with('$'))
                && let Some(turned) = turned(object)
            {
                *value = turned;
            }
        }
        _ => {}
    }
}

/// What an object stands for; what is inside it is turned already
fn turned(object: &Map<String, Value>) -> Option<Value> {
    if object.len() == 2 {
        return pair(object);
    }
    let (key, value) = object.iter().next()?;
    let text = value.as_str();
    Some(match key.as_str() {
        "$oid" => Value::from(text.filter(|id| id.len() == 24 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))?.to_ascii_lowercase()),
        "$date" => match value {
            Value::String(text) => date(parse_date(text)?),
            // `{"$numberLong": ...}` is a number by now
            Value::Number(number) => date(DateTime::from_timestamp_millis(number.as_i64()?)?),
            _ => return None,
        },
        "$numberInt" => Value::from(text?.parse::<i32>().ok()?),
        "$numberLong" => Value::from(text?.parse::<i64>().ok()?),
        "$numberDouble" => match text? {
            // JSON has no numbers for these
            special @ ("NaN" | "Infinity" | "-Infinity") => Value::from(special),
            number => Value::Number(serde_json::Number::from_f64(number.parse().ok()?)?),
        },
        "$numberDecimal" | "$symbol" | "$code" => Value::from(text?),
        "$uuid" => {
            let uuid = text?;
            let hyphens = |(at, byte): (usize, u8)| if matches!(at, 8 | 13 | 18 | 23) { byte == b'-' } else { byte.is_ascii_hexdigit() };
            (uuid.len() == 36 && uuid.bytes().enumerate().all(hyphens)).then(|| Value::from(uuid.to_ascii_lowercase()))?
        }
        "$binary" => {
            let (data, kind) = two(value, "base64", "subType")?;
            binary(data.as_str()?, kind.as_str()?)?
        }
        "$regularExpression" => {
            let (pattern, options) = two(value, "pattern", "options")?;
            Value::from(format!("/{}/{}", pattern.as_str()?, options.as_str()?))
        }
        "$timestamp" => {
            let (t, i) = two(value, "t", "i")?;
            let part = |value: &Value| value.as_u64().filter(|&value| value <= u64::from(u32::MAX));
            serde_json::json!({ "t": part(t)?, "i": part(i)? })
        }
        "$minKey" => (value.as_u64() == Some(1)).then(|| Value::from("MinKey"))?,
        "$maxKey" => (value.as_u64() == Some(1)).then(|| Value::from("MaxKey"))?,
        "$undefined" => (value.as_bool() == Some(true)).then_some(Value::Null)?,
        _ => return None,
    })
}

/// The older forms, which have two keys side by side
fn pair(object: &Map<String, Value>) -> Option<Value> {
    if let (Some(data), Some(kind)) = (object.get("$binary"), object.get("$type")) {
        return binary(data.as_str()?, kind.as_str()?);
    }
    let (pattern, options) = (object.get("$regex")?.as_str()?, object.get("$options")?.as_str()?);
    Some(Value::from(format!("/{pattern}/{options}")))
}

/// The values of an object that has these two keys and no other
fn two<'a>(value: &'a Value, first: &str, second: &str) -> Option<(&'a Value, &'a Value)> {
    let object = value.as_object().filter(|object| object.len() == 2)?;
    Some((object.get(first)?, object.get(second)?))
}

fn parse_date(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        // Old exports write the zone as `+0000`
        .or_else(|_| DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .ok()
        .map(|date| date.with_timezone(&Utc))
}

/// `YYYY-MM-DDTHH:MM:SS.sssZ`
fn date(date: DateTime<Utc>) -> Value {
    Value::from(date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// A UUID as it is usually written, anything else as hex digits
fn binary(data: &str, kind: &str) -> Option<Value> {
    if kind.is_empty() || kind.len() > 2 {
        return None;
    }
    let kind = u8::from_str_radix(kind, 16).ok()?;
    let bytes = base64(data)?;
    let mut text = String::with_capacity(bytes.len() * 2 + 4);
    let uuid = matches!(kind, 3 | 4) && bytes.len() == 16;
    for (at, byte) in bytes.iter().enumerate() {
        if uuid && matches!(at, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        write!(text, "{byte:02x}").ok()?;
    }
    Some(Value::from(text))
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let padding = text.iter().rev().take_while(|&&byte| byte == b'=').count();
    if padding > 2 {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0u32);
    for &byte in &text[..text.len() - padding] {
        let six = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(six);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    Some(bytes)
}
