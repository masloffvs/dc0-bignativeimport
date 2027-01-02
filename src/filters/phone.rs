use super::Invalid;
use phonenumber::country;
use phonenumber::metadata::Database;
use std::cell::LazyCell;

// The numbering plans, a copy of the file that the `phonenumber` crate is built from (Google libphonenumber,
// Apache-2.0). The database of the crate is one for the whole process with a lock around its regular expressions, which
// the threads that clean rows would all wait for; every thread gets its own instead.
thread_local! {
    static PLANS: LazyCell<Database> = LazyCell::new(|| {
        Database::parse(include_str!("../../assets/PhoneNumberMetadata.xml")).expect("the numbering plans are valid")
    });
}

/// `+79991234567`. A number that the numbering plan of its country does not have is refused, not guessed.
pub fn e164(value: &str, region: Option<country::Id>) -> Result<String, Invalid> {
    let value = value.trim();
    if value.chars().any(|c| !(c.is_ascii_digit() || " \u{a0}()-.+/".contains(c))) {
        return Err("is not one phone number: it has letters or a list of numbers");
    }
    let value = value.strip_prefix("00").map_or_else(|| value.to_string(), |rest| format!("+{rest}"));
    let digits = value.chars().filter(char::is_ascii_digit).count();
    if !(7..=15).contains(&digits) {
        return Err("is not a phone number: a number has 7 to 15 digits");
    }
    // Numbers are often written with the country code and without the plus
    let candidates = [
        Some((region, value.clone())),
        (!value.starts_with('+') && digits >= 11).then(|| (None, format!("+{value}"))),
    ];
    let found = PLANS.with(|plans| {
        candidates.into_iter().flatten().find_map(|(region, text)| {
            let number = phonenumber::parse_with(plans, region, &text).ok()?;
            // E.164 is the code and the national number. The formatter of the crate goes through every rule of how the
            // country writes its numbers before it finds that it needs none, which costs as much as the check itself
            phonenumber::is_valid_with(plans, &number).then(|| format!("+{}{}", number.country().code(), number.national()))
        })
    });
    if let Some(found) = found {
        return Ok(found);
    }
    Err(if region.is_none() && !value.starts_with('+') {
        "has no country code and the region is not set"
    } else {
        "is not a valid phone number"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_numbers() {
        let ru = Some(country::Id::RU);
        for value in ["8 (916) 123-45-67", "+7 916 123 45 67", "79161234567", "9161234567", "007 916 123-45-67"] {
            assert_eq!(e164(value, ru).as_deref(), Ok("+79161234567"), "{value}");
        }
    }

    #[test]
    fn what_cannot_be_read() {
        assert!(e164("call me", None).is_err());
        assert!(e164("+7 916 123-45-67, +7 916 123-45-68", None).is_err());
        assert!(e164("123", None).is_err());
        assert!(e164("9161234567", None).is_err());
        assert_eq!(e164("+1 (202) 555-0143", None).as_deref(), Ok("+12025550143"));
    }
}
