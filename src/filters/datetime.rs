//! Dates into what dc0 takes: `2024-03-31` or `2024-03-31T10:00:00+03:00`, years 1900 to 2299.

use super::Invalid;
use anyhow::{Result, anyhow};
use chrono::{Datelike, NaiveDate, Utc};

const ERROR: Invalid = "is not a date";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DateOrder {
    DayFirst,
    MonthFirst,
}

/// `+03:00`, `-0500` or `Z` as minutes
pub fn parse_offset(value: &str) -> Result<i32> {
    offset_minutes(value).ok_or_else(|| anyhow!("\"{value}\" is not a time zone offset such as +03:00"))
}

fn offset_minutes(value: &str) -> Option<i32> {
    if value.eq_ignore_ascii_case("z") {
        return Some(0);
    }
    let sign = match value.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = value[1..].chars().filter(|&c| c != ':').collect();
    if !matches!(digits.len(), 2 | 4) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = if digits.len() == 4 { digits[2..].parse().ok()? } else { 0 };
    (hours <= 14 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}

struct Parts {
    first: (u32, usize),
    second: u32,
    third: (u32, usize),
}

fn split_date(date: &str) -> Option<Parts> {
    let separator = date.chars().find(|c| matches!(c, '.' | '/' | '-'))?;
    let mut parts = date.split(separator);
    let (Some(first), Some(second), Some(third), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let number = |part: &str| -> Option<(u32, usize)> {
        (matches!(part.len(), 1 | 2 | 4) && part.bytes().all(|byte| byte.is_ascii_digit())).then(|| Some((part.parse().ok()?, part.len())))?
    };
    let second = number(second)?;
    (second.1 <= 2).then_some(Parts {
        first: number(first)?,
        second: second.0,
        third: number(third)?,
    })
}

/// Which of the two numbers is the day, when a value can only be read one way
pub fn date_order(value: &str) -> Option<DateOrder> {
    let parts = split_date(value.trim().split([' ', 'T']).next()?)?;
    if parts.first.1 == 4 {
        None
    } else if parts.first.0 > 12 {
        Some(DateOrder::DayFirst)
    } else if parts.second > 12 {
        Some(DateOrder::MonthFirst)
    } else {
        None
    }
}

/// A time without a zone is taken to be at `offset` minutes from UTC
pub fn to_iso(value: &str, order: DateOrder, offset: i32) -> Result<String, Invalid> {
    let value = value.trim();
    let (date, time) = match value.split_once([' ', 'T']) {
        Some((date, time)) => (date, Some(time.trim())),
        None => (value, None),
    };
    let parts = split_date(date).ok_or(ERROR)?;
    let (year, month, day) = if parts.first.1 == 4 {
        (parts.first.0, parts.second, parts.third.0)
    } else {
        let year = match parts.third {
            (year, 4) => year,
            // Two digits: this century up to the current year, the last one after it
            (year, 2) if year <= Utc::now().year() as u32 % 100 => 2000 + year,
            (year, 2) => 1900 + year,
            _ => return Err(ERROR),
        };
        match order {
            DateOrder::DayFirst => (year, parts.second, parts.first.0),
            DateOrder::MonthFirst => (year, parts.first.0, parts.second),
        }
    };
    let date = NaiveDate::from_ymd_opt(year as i32, month, day).ok_or("is a date that does not exist")?;
    if !(1900..2299).contains(&date.year()) {
        return Err("must be between the years 1900 and 2299");
    }
    // Not `date.format`, which reads its pattern again for every row. The years here have four digits
    let date = format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day());
    let Some(time) = time else { return Ok(date) };

    let (clock, zone) = match time.find(['Z', 'z', '+', '-']) {
        Some(at) => (time[..at].trim_end(), Some(offset_minutes(&time[at..]).ok_or(ERROR)?)),
        None => (time, None),
    };
    let mut fields = clock.split(':');
    let mut field = |max: u32| -> Result<u32, Invalid> {
        let text = fields.next().unwrap_or("0");
        text.parse().ok().filter(|&number| number <= max && text.len() <= 2).ok_or(ERROR)
    };
    if !clock.contains(':') {
        return Err(ERROR);
    }
    let (hours, minutes) = (field(23)?, field(59)?);
    let seconds_text = fields.next().unwrap_or("0");
    let (seconds, fraction) = seconds_text.split_once(['.', ',']).unwrap_or((seconds_text, ""));
    let seconds: u32 = seconds.parse().ok().filter(|&number| number <= 59).ok_or(ERROR)?;
    if fields.next().is_some() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ERROR);
    }
    let fraction = if fraction.is_empty() {
        String::new()
    } else {
        format!(".{}", &fraction[..fraction.len().min(3)])
    };
    let zone = zone.unwrap_or(offset);
    let sign = if zone < 0 { '-' } else { '+' };
    Ok(format!(
        "{date}T{hours:02}:{minutes:02}:{seconds:02}{fraction}{sign}{:02}:{:02}",
        zone.abs() / 60,
        zone.abs() % 60
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use DateOrder::{DayFirst, MonthFirst};

    #[test]
    fn formats() {
        assert_eq!(to_iso("31.03.2024", DayFirst, 0).as_deref(), Ok("2024-03-31"));
        assert_eq!(to_iso("03/31/2024", MonthFirst, 0).as_deref(), Ok("2024-03-31"));
        assert_eq!(to_iso("2024-03-31 9:05", DayFirst, 180).as_deref(), Ok("2024-03-31T09:05:00+03:00"));
        assert_eq!(to_iso("2024-03-31T09:05:07.123456Z", DayFirst, 180).as_deref(), Ok("2024-03-31T09:05:07.123+00:00"));
        assert_eq!(to_iso("5.6.85", DayFirst, 0).as_deref(), Ok("1985-06-05"));
    }

    #[test]
    fn impossible_dates_are_refused() {
        for value in ["31.02.2024", "01.01.1800", "2024-13-01", "tomorrow", "1.2", "01.01.2024 25:00", "01.01.2024 noon"] {
            assert!(to_iso(value, DayFirst, 0).is_err(), "{value}");
        }
    }

    #[test]
    fn order_of_day_and_month() {
        assert_eq!(date_order("25.01.2024"), Some(DayFirst));
        assert_eq!(date_order("01/25/2024"), Some(MonthFirst));
        assert_eq!(date_order("01.02.2024"), None);
    }
}
