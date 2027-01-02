//! Numbers as people write them: `1 234,56`, `1,234.56`, `$10`, `1 500 руб.`

use super::Invalid;
use crate::text::translit;
use std::borrow::Cow;

const ERROR: Invalid = "is not a number";

/// Canonical form: `-1234.56`. Thousands must be grouped by three, so `1,23` is never read as 123.
pub fn to_number(value: &str, decimal: char) -> Result<String, Invalid> {
    let mut text = value.trim().trim_matches(['$', '€', '£', '¥', '₽']).trim().to_string();
    // A number that ends with a digit has no name of a currency after it
    let named = !text.ends_with(|c: char| c.is_ascii_digit());
    for currency in ["руб.", "руб", "р.", "rub", "usd", "eur"].into_iter().filter(|_| named) {
        let start = text.len().checked_sub(currency.len());
        if let Some(start) = start
            && text.is_char_boundary(start)
            && translit(&text[start..]) == translit(currency)
        {
            text.truncate(start);
            text = text.trim().to_string();
            break;
        }
    }
    // Exponents are only written by programs, and never with grouping
    if text.contains(['e', 'E']) {
        return text.parse::<f64>().ok().filter(|number| number.is_finite()).map(|_| text.clone()).ok_or(ERROR);
    }
    let (sign, text) = match text.strip_prefix(['-', '−']) {
        Some(rest) => ("-", rest),
        None => ("", text.strip_prefix('+').unwrap_or(&text)),
    };
    let (whole, fraction) = match text.split_once(decimal) {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    // Most numbers are not grouped, and taking one apart costs far more than reading it
    let whole = if digits(whole) {
        Cow::Borrowed(whole)
    } else {
        let other = if decimal == '.' { ',' } else { '.' };
        let groups: Vec<&str> = whole.split([' ', '\u{a0}', '\u{202f}', '\'', other]).collect();
        if !groups.iter().all(|group| digits(group)) || (groups.len() > 1 && (groups[0].len() > 3 || groups[1..].iter().any(|group| group.len() != 3))) {
            return Err(ERROR);
        }
        Cow::Owned(groups.concat())
    };
    match fraction {
        None => Ok(format!("{sign}{whole}")),
        Some(fraction) if digits(fraction) => Ok(format!("{sign}{whole}.{fraction}")),
        Some(_) => Err(ERROR),
    }
}

pub fn to_integer(value: &str, decimal: char) -> Result<String, Invalid> {
    let number = to_number(value, decimal)?;
    let whole = match number.split_once('.') {
        Some((whole, fraction)) if fraction.bytes().all(|byte| byte == b'0') => whole,
        Some(_) => return Err("has a fraction, the column holds integers"),
        None => &number,
    };
    whole.parse::<i64>().map(|number| number.to_string()).map_err(|_| "is out of the 64-bit range")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_by_people() {
        assert_eq!(to_number("1 234,56", ',').as_deref(), Ok("1234.56"));
        assert_eq!(to_number("1,234.56", '.').as_deref(), Ok("1234.56"));
        assert_eq!(to_number("$10", '.').as_deref(), Ok("10"));
        assert_eq!(to_number("1 500 руб.", ',').as_deref(), Ok("1500"));
        assert_eq!(to_integer("-1 000 000", '.').as_deref(), Ok("-1000000"));
        assert_eq!(to_integer("5.00", '.').as_deref(), Ok("5"));
    }

    #[test]
    fn nothing_is_guessed() {
        for value in ["1,23", "12 34", "abc", "", "1.2.3", "50%", "."] {
            assert!(to_number(value, '.').is_err(), "{value}");
        }
        assert!(to_integer("1.5", '.').is_err());
        assert!(to_integer("99999999999999999999", '.').is_err());
    }
}
