//! A filter takes a value and gives back a cleaner one, nothing (the value is missing) or an error. A column has a
//! chain of them, written in the plan as strings: `name` or `name:argument`.
//!
//! A new one: its function in one of the files here and a line in [`Filter::parse`].

mod datetime;
mod name;
mod number;
mod phone;

pub use datetime::{DateOrder, date_order, parse_offset, to_iso};
pub use number::to_number;

use anyhow::{Result, bail};
use phonenumber::country;

pub type Invalid = &'static str;

#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    /// Spaces at both ends and invisible characters
    Trim,
    /// Runs of spaces become one
    Spaces,
    /// `NULL`, `N/A`, `-` and the like become a missing value
    Nulls,
    Lower,
    Upper,
    /// Names of people
    Name,
    /// Names of places
    Title,
    /// E.164: `phone:RU` reads numbers without a country code as Russian ones
    Phone(Option<country::Id>),
    Email,
    /// `integer`, `integer:,`: the argument is the decimal separator, the other one groups thousands
    Integer(char),
    Number(char),
    Boolean,
    /// `date:dmy`, `date:mdy:+03:00`: ISO 8601, times without a zone get the offset
    Date(DateOrder, i32),
}

impl Filter {
    pub fn parse(spec: &str) -> Result<Self> {
        let (name, argument) = match spec.split_once(':') {
            Some((name, argument)) => (name, Some(argument)),
            None => (spec, None),
        };
        let decimal = || match argument {
            None | Some(".") => Ok('.'),
            Some(",") => Ok(','),
            Some(other) => bail!("filter \"{spec}\": the decimal separator is \".\" or \",\", not \"{other}\""),
        };
        Ok(match name {
            "trim" => Self::Trim,
            "spaces" => Self::Spaces,
            "nulls" => Self::Nulls,
            "lower" => Self::Lower,
            "upper" => Self::Upper,
            "name" => Self::Name,
            "title" => Self::Title,
            "phone" => Self::Phone(match argument {
                None => None,
                Some(region) => match region.to_ascii_uppercase().parse() {
                    Ok(id) => Some(id),
                    Err(_) => bail!("filter \"{spec}\": \"{region}\" is not a two-letter country code"),
                },
            }),
            "email" => Self::Email,
            "integer" => Self::Integer(decimal()?),
            "number" => Self::Number(decimal()?),
            "boolean" => Self::Boolean,
            "date" => {
                let (order, offset) = match argument {
                    Some(value) => value.split_once(':').map_or((value, None), |(order, offset)| (order, Some(offset))),
                    None => ("dmy", None),
                };
                let order = match order {
                    "dmy" => DateOrder::DayFirst,
                    "mdy" => DateOrder::MonthFirst,
                    other => bail!("filter \"{spec}\": the order is \"dmy\" or \"mdy\", not \"{other}\""),
                };
                Self::Date(order, offset.map(parse_offset).transpose()?.unwrap_or(0))
            }
            _ => bail!("unknown filter \"{spec}\""),
        })
    }

    /// Whether the value can be refused: then the one before is worth keeping
    pub fn can_fail(&self) -> bool {
        matches!(self, Self::Phone(_) | Self::Email | Self::Integer(_) | Self::Number(_) | Self::Boolean | Self::Date(..))
    }

    /// Most values of a large file are clean already: they are given back as they came, without a copy
    pub fn apply(&self, value: String) -> Result<Option<String>, Invalid> {
        Ok(Some(match self {
            Self::Trim if value.trim().len() == value.len() && !value.contains(is_invisible) => value,
            Self::Trim => value.chars().filter(|&c| !is_invisible(c)).collect::<String>().trim().to_string(),
            Self::Spaces if is_spaced(&value) => value,
            Self::Spaces => value.split_whitespace().collect::<Vec<_>>().join(" "),
            Self::Nulls => return Ok((!is_null(&value)).then_some(value)),
            Self::Lower => value.to_lowercase(),
            Self::Upper => value.to_uppercase(),
            Self::Name | Self::Title if name::is_cased(&value) => value,
            Self::Name => name::person(&value),
            Self::Title => name::title(&value),
            Self::Phone(region) => phone::e164(&value, *region)?,
            Self::Email => email(&value)?,
            Self::Integer(decimal) => number::to_integer(&value, *decimal)?,
            Self::Number(decimal) => number::to_number(&value, *decimal)?,
            Self::Boolean => boolean(&value).ok_or("is not a yes or no value")?.to_string(),
            Self::Date(order, offset) => to_iso(&value, *order, *offset)?,
        }))
    }
}

/// Whether the words are already separated by single spaces and nothing else
fn is_spaced(value: &str) -> bool {
    let mut after_space = true;
    for c in value.chars() {
        let space = c.is_whitespace();
        if space && (c != ' ' || after_space) {
            return false;
        }
        after_space = space;
    }
    value.is_empty() || !after_space
}

/// Control characters other than line breaks and tabs, zero-width characters, the byte order mark
fn is_invisible(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}')
}

pub fn is_null(value: &str) -> bool {
    let value = value.trim();
    value.is_empty()
        || ["null", "nil", "none", "n/a", "na", "#n/a", "nan", "-", "--", "\\n", "undefined"]
            .iter()
            .any(|null| value.eq_ignore_ascii_case(null))
}

/// Yes and no, in Latin and in transliterated Cyrillic
pub fn boolean(value: &str) -> Option<bool> {
    match crate::text::translit(value.trim()).as_str() {
        "true" | "t" | "yes" | "y" | "1" | "da" | "on" | "+" => Some(true),
        "false" | "f" | "no" | "n" | "0" | "net" | "off" => Some(false),
        _ => None,
    }
}

pub fn email(value: &str) -> Result<String, Invalid> {
    let value = value.trim().trim_start_matches("mailto:").trim_matches(['<', '>', '"', '\'', ',', ';', '.']).to_lowercase();
    let valid = value.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.contains("..")
            && !domain.contains('@')
            && !value.contains(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '<' | '>'))
    });
    if valid { Ok(value) } else { Err("is not an email address") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(spec: &str, value: &str) -> Result<Option<String>, Invalid> {
        Filter::parse(spec).unwrap().apply(value.to_string())
    }

    #[test]
    fn cleaning() {
        assert_eq!(run("trim", " \u{feff}a\u{200b}b \u{0}"), Ok(Some("ab".into())));
        assert_eq!(run("spaces", "a   b\tc"), Ok(Some("a b c".into())));
        assert_eq!(run("nulls", "N/A"), Ok(None));
        assert_eq!(run("email", " <John.Doe@Example.COM>; "), Ok(Some("john.doe@example.com".into())));
        assert!(run("email", "john at example.com").is_err());
        assert_eq!(run("boolean", "Да"), Ok(Some("true".into())));
    }

    #[test]
    fn a_value_given_back_as_it_came_is_what_cleaning_would_have_made() {
        let values = [
            "",
            " ",
            "a",
            " a ",
            "a ",
            "a  b",
            "a b",
            "a\tb",
            "a\u{a0}b",
            "\u{feff}a",
            "a\u{200b}",
            "Анна Петрова",
            "АННА петрова",
            "McDonald",
            "Ǆ ǅ",
            "ΟΔΟΣ Οδος",
        ];
        for value in values {
            let trimmed = value.chars().filter(|&c| !is_invisible(c)).collect::<String>().trim().to_string();
            let spaced = value.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(run("trim", value), Ok(Some(trimmed)), "{value:?}");
            assert_eq!(run("spaces", value), Ok(Some(spaced)), "{value:?}");
            assert_eq!(run("name", value), Ok(Some(name::person(value))), "{value:?}");
            assert_eq!(run("title", value), Ok(Some(name::title(value))), "{value:?}");
        }
    }

    #[test]
    fn unknown_filters_are_refused() {
        assert!(Filter::parse("shout").is_err());
        assert!(Filter::parse("number:x").is_err());
        assert!(Filter::parse("phone:XX1").is_err());
    }
}
