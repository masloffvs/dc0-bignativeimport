//! Which numbers a parser would change without saying so: integers over 64 bits and decimals with more digits than a
//! float holds. Those are read as texts, every digit as it is written.

use super::scan::special;
use std::io::Write;
use std::ops::Range;

/// What a number is made of
fn part(byte: u8) -> bool {
    byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-')
}

/// Where the numbers of a document are whose digits would be lost
pub fn lossy(document: &[u8]) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < document.len() {
        match document[at] {
            b'"' => {
                at += 1;
                while let Some(next) = document.get(at..).and_then(special) {
                    at += next;
                    match document[at] {
                        b'"' => break,
                        b'\\' => at += 2,
                        _ => at += 1,
                    }
                }
                at += 1;
            }
            b'-' | b'0'..=b'9' => {
                let length = document[at..].iter().position(|&byte| !part(byte)).unwrap_or(document.len() - at);
                if !kept(&document[at..at + length]) {
                    found.push(at..at + length);
                }
                at += length;
            }
            _ => at += 1,
        }
    }
    found
}

/// False when a number written so loses digits on being read. Anything that is not a number of JSON is true: the parser
/// has to see it as it is and refuse it.
fn kept(token: &[u8]) -> bool {
    // The common case first: short and without an exponent nothing can be lost
    if token.len() < 16 && !token.iter().any(|&byte| byte | 0x20 == b'e') {
        return true;
    }
    let Ok(text) = std::str::from_utf8(token) else { return true };
    let Some(whole) = well_formed(text) else { return true };
    if whole {
        return text.parse::<i64>().is_ok() || text.parse::<u64>().is_ok();
    }
    // A zero however it is written
    let Some(written) = Decimal::of(token) else { return true };
    let Ok(value) = text.parse::<f64>() else { return true };
    // Too large, or so small that it turns into zero
    if !value.is_finite() || value == 0.0 {
        return false;
    }
    // Any 15 digits survive, up to 17 may be what a float was written with: the shortest form or all of them
    (written.length <= 15 && value.abs() >= f64::MIN_POSITIVE) || written.is(format_args!("{value:e}")) || written.is(format_args!("{value:.16e}"))
}

/// Whether the text is a number of JSON, and then whether it is a whole one
fn well_formed(text: &str) -> Option<bool> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let text = text.strip_prefix('-').unwrap_or(text);
    let (text, exponent) = match text.split_once(['e', 'E']) {
        Some((text, exponent)) => (text, Some(exponent.strip_prefix(['+', '-']).unwrap_or(exponent))),
        None => (text, None),
    };
    let (integer, fraction) = match text.split_once('.') {
        Some((integer, fraction)) => (integer, Some(fraction)),
        None => (text, None),
    };
    let fine = digits(integer) && (integer.len() == 1 || !integer.starts_with('0')) && fraction.is_none_or(digits) && exponent.is_none_or(digits);
    fine.then_some(fraction.is_none() && exponent.is_none())
}

/// The value of a decimal apart from its sign and from how it is written
struct Decimal<'a> {
    /// From the first digit that is not zero to the last one, the point may be among them
    digits: &'a [u8],
    /// How many digits those are
    length: usize,
    /// The power of ten of the first one
    exponent: i64,
}

impl<'a> Decimal<'a> {
    /// None for zero
    fn of(number: &'a [u8]) -> Option<Self> {
        let end = number.iter().position(|&byte| byte | 0x20 == b'e').unwrap_or(number.len());
        let mantissa = &number[..end];
        let significant = |byte: &u8| matches!(byte, b'1'..=b'9');
        let first = mantissa.iter().position(significant)?;
        let last = mantissa.iter().rposition(significant)?;
        let point = mantissa.iter().position(|&byte| byte == b'.').unwrap_or(end);
        let written = number
            .get(end + 1..)
            .and_then(|text| std::str::from_utf8(text).ok())
            .and_then(|text| text.parse::<i64>().ok());
        let place = point as i64 - first as i64 - i64::from(first < point);
        Some(Self {
            digits: &mantissa[first..=last],
            length: last - first + 1 - usize::from(first < point && point < last),
            exponent: written.unwrap_or(0).saturating_add(place),
        })
    }

    /// The same value as a float printed this way
    fn is(&self, printed: std::fmt::Arguments) -> bool {
        let mut buffer = [0; 48];
        let mut rest = &mut buffer[..];
        if rest.write_fmt(printed).is_err() {
            return false;
        }
        let unused = rest.len();
        let used = buffer.len() - unused;
        Decimal::of(&buffer[..used]).is_some_and(|other| {
            let digits = |digits: &'a [u8]| digits.iter().filter(|byte| byte.is_ascii_digit());
            self.exponent == other.exponent && self.length == other.length && digits(self.digits).eq(other.digits.iter().filter(|byte| byte.is_ascii_digit()))
        })
    }
}
