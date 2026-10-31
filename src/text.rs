//! Small text helpers shared by the heuristics modules.

/// Lowercases text and strips Czech/Slovak diacritics so keyword matching
/// works for both "vyhledej" and "vyhledéj"-style typos and unaccented input.
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'ä' => 'a',
            'č' => 'c',
            'ď' => 'd',
            'é' | 'ě' | 'ë' => 'e',
            'í' => 'i',
            'ľ' | 'ĺ' => 'l',
            'ň' => 'n',
            'ó' | 'ô' | 'ö' => 'o',
            'ř' | 'ŕ' => 'r',
            'š' => 's',
            'ť' => 't',
            'ú' | 'ů' | 'ü' => 'u',
            'ý' => 'y',
            'ž' => 'z',
            other => other,
        })
        .collect()
}

/// Splits folded text into alphanumeric words.
pub fn words(folded: &str) -> Vec<&str> {
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect()
}

/// True when any word starts with one of the given stems. Stems handle Czech
/// inflection ("cena", "ceny", "cenu") without a full stemmer.
pub fn has_stem(words: &[&str], stems: &[&str]) -> bool {
    words
        .iter()
        .any(|word| stems.iter().any(|stem| word.starts_with(stem)))
}

/// True when the folded text contains any of the phrases.
pub fn has_phrase(folded: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| folded.contains(phrase))
}

const GREETINGS: &[&str] = &[
    "ahoj",
    "cau",
    "nazdar",
    "zdravim",
    "dobry den",
    "dobre rano",
    "dobry vecer",
    "dobrou noc",
    "diky",
    "dekuji",
    "dekuju",
    "jak se mas",
    "hello",
    "hi",
    "hey",
    "good morning",
    "good evening",
    "thanks",
    "thank you",
    "how are you",
];

/// Short greetings and thanks that need neither memory nor search.
pub fn is_smalltalk(folded: &str) -> bool {
    let trimmed = folded.trim();
    words(trimmed).len() <= 5
        && GREETINGS.iter().any(|greeting| {
            trimmed.starts_with(greeting)
                && !trimmed[greeting.len()..].starts_with(|c: char| c.is_alphanumeric())
        })
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((index, _)) => format!("{}…", text[..index].trim_end()),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_czech() {
        assert_eq!(fold("Příliš žluťoučký kůň"), "prilis zlutoucky kun");
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate_chars("čččč", 2), "čč…");
        assert_eq!(truncate_chars("ab", 5), "ab");
    }
}
