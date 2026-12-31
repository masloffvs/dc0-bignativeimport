//! Headers and names. Data may be in Cyrillic, dc0 names are Latin: everything is compared after transliteration,
//! so the dictionaries of the detector stay plain ASCII.

fn latin(c: char) -> Option<&'static str> {
    Some(match c {
        'а' => "a",
        'б' => "b",
        'в' => "v",
        'г' | 'ґ' | 'ғ' => "g",
        'д' => "d",
        'е' | 'ё' | 'э' | 'є' => "e",
        'ж' => "zh",
        'з' => "z",
        'и' | 'і' | 'ї' => "i",
        'й' | 'ы' => "y",
        'к' | 'қ' => "k",
        'л' => "l",
        'м' => "m",
        'н' | 'ң' => "n",
        'о' | 'ө' => "o",
        'п' => "p",
        'р' => "r",
        'с' => "s",
        'т' => "t",
        'у' | 'ұ' | 'ү' => "u",
        'ф' => "f",
        'х' | 'һ' => "h",
        'ц' => "ts",
        'ч' => "ch",
        'ш' => "sh",
        'щ' => "sch",
        'ъ' | 'ь' => "",
        'ю' => "yu",
        'я' | 'ә' => "ya",
        _ => return None,
    })
}

/// Lowercase with Cyrillic letters written in Latin ones
pub fn translit(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    for c in value.chars().flat_map(char::to_lowercase) {
        match latin(c) {
            Some(text) => result.push_str(text),
            None => result.push(c),
        }
    }
    result
}

pub fn has_cyrillic(value: &str) -> bool {
    value.chars().any(|c| ('\u{0400}'..='\u{04ff}').contains(&c))
}

/// Words of a header: `ClientPhone_2` is `client`, `phone`, `2`
pub fn words(header: &str) -> Vec<String> {
    let mut spaced = String::new();
    let mut previous_lower = false;
    for c in header.chars() {
        if previous_lower && c.is_uppercase() {
            spaced.push(' ');
        }
        previous_lower = c.is_lowercase();
        spaced.push(c);
    }
    translit(&spaced)
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// A name dc0 accepts for a table or a column: `^[a-z][a-z0-9_]{0,62}$`
pub fn identifier(value: &str, fallback: &str) -> String {
    let mut name = words(value).join("_");
    if name.is_empty() {
        name = fallback.to_string();
    }
    if !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        name = format!("c_{name}");
    }
    name.truncate(63);
    name
}

/// Adds `_2`, `_3`... until the name is free; names that differ only by case are the same one
pub fn unique(name: String, taken: &mut std::collections::HashSet<String>) -> String {
    let mut candidate = name.clone();
    for number in 2.. {
        if taken.insert(candidate.to_ascii_lowercase()) {
            break;
        }
        let suffix = format!("_{number}");
        candidate = format!("{}{suffix}", &name[..name.len().min(63 - suffix.len())]);
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyrillic_headers_become_latin_names() {
        assert_eq!(identifier("Дата рождения", "x"), "data_rozhdeniya");
        assert_eq!(identifier("ClientPhone 2", "x"), "client_phone_2");
        assert_eq!(identifier("2024", "x"), "c_2024");
        assert_eq!(identifier("???", "column_3"), "column_3");
    }

    #[test]
    fn repeated_names_get_numbers() {
        let mut taken = Default::default();
        assert_eq!(unique("phone".into(), &mut taken), "phone");
        assert_eq!(unique("phone".into(), &mut taken), "phone_2");
    }
}
