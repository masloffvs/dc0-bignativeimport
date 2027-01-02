//! Capitalization. Only words written all in lower or all in upper case are changed: `McDonald` was typed with care.

use crate::text::translit;

/// Parts of names that are written in lower case when they are not the first word
const PARTICLES: &[&str] = &[
    "de", "del", "der", "den", "di", "da", "du", "van", "von", "la", "le", "bin", "ibn", "ogly", "oglu", "kyzy", "uly", "y",
];
const ROMAN: &[&str] = &["ii", "iii", "iv", "vi", "vii", "viii"];

/// Whether every word mixes the cases, so that none of them would be changed
pub fn is_cased(value: &str) -> bool {
    value
        .split(' ')
        .all(|word| word.is_empty() || (word.chars().any(changes_to_lower) && word.chars().any(changes_to_upper)))
}

fn changes_to_lower(c: char) -> bool {
    !c.to_lowercase().eq([c])
}

fn changes_to_upper(c: char) -> bool {
    !c.to_uppercase().eq([c])
}

pub fn person(value: &str) -> String {
    recase(value, true)
}

pub fn title(value: &str) -> String {
    recase(value, false)
}

fn recase(value: &str, person: bool) -> String {
    value
        .split(' ')
        .enumerate()
        .map(|(index, word)| {
            let lower = word.to_lowercase();
            if word != lower && word != word.to_uppercase() {
                return word.to_string();
            }
            let latin = translit(word);
            if person && index > 0 && PARTICLES.contains(&latin.as_str()) {
                return lower;
            }
            if person && ROMAN.contains(&latin.as_str()) && word.is_ascii() {
                return word.to_uppercase();
            }
            capitalize(&lower)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A capital letter at the start and after `-`, `.`, `(`, and after an apostrophe that follows one letter (`O'Neil`)
fn capitalize(word: &str) -> String {
    let mut result = String::with_capacity(word.len());
    let mut letters = 0;
    let mut start = true;
    for c in word.chars() {
        if start && c.is_alphabetic() {
            result.extend(c.to_uppercase());
        } else {
            result.push(c);
        }
        if c.is_alphabetic() {
            letters += 1;
            start = false;
        } else {
            start = matches!(c, '-' | '.' | '(' | '"') || (matches!(c, '\'' | '’') && letters == 1);
            letters = 0;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(person("иванов иван иванович"), "Иванов Иван Иванович");
        assert_eq!(person("ПЕТРОВА-ВОДКИНА АННА"), "Петрова-Водкина Анна");
        assert_eq!(person("мамедов али оглы"), "Мамедов Али оглы");
        assert_eq!(person("o'neil john iii"), "O'Neil John III");
        assert_eq!(person("LUDWIG VAN BEETHOVEN"), "Ludwig van Beethoven");
        assert_eq!(person("McDonald ronald"), "McDonald Ronald");
        assert_eq!(person("и.и. петров"), "И.И. Петров");
    }

    #[test]
    fn places() {
        assert_eq!(title("САНКТ-ПЕТЕРБУРГ"), "Санкт-Петербург");
        assert_eq!(title("new york"), "New York");
    }
}
