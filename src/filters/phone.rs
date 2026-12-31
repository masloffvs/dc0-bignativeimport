use super::Invalid;
use phonenumber::{Mode, country};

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
    for (region, text) in candidates.into_iter().flatten() {
        if let Ok(number) = phonenumber::parse(region, &text)
            && phonenumber::is_valid(&number)
        {
            return Ok(number.format().mode(Mode::E164).to_string());
        }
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
