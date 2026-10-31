//! Decides whether a message needs fresh information from the web.
//!
//! The web-search toggle only *permits* searching. Each message is classified
//! with cheap keyword rules (Czech and English, diacritics-insensitive) instead
//! of an extra model call, which would cost a minute or more on CPU-only
//! hardware. Reasons are static strings so they can be logged without
//! exposing the message itself.

use crate::text::{fold, has_phrase, has_stem, words};

#[derive(Debug, PartialEq, Eq)]
pub enum SearchDecision {
    Skip(&'static str),
    Search { query: String, reason: &'static str },
}

const EXPLICIT_PHRASES: &[&str] = &[
    "vyhledej",
    "vyhledat",
    "vyhledejte",
    "najdi na",
    "najdete na",
    "hledej na",
    "podivej se na internet",
    "podivej se na web",
    "mrkni na internet",
    "mrkni na web",
    "zjisti na internetu",
    "zjisti na webu",
    "na internetu",
    "na webu",
    "na netu",
    "googl",
    "search the web",
    "search online",
    "search for",
    "search the internet",
    "look up",
    "look it up",
    "browse the web",
    "check online",
    "check the web",
];

const MEMORY_PHRASES: &[&str] = &[
    "zapamatuj",
    "pamatuj si",
    "zapomen",
    "nezapomen",
    "remember that",
    "remember this",
    "remember my",
    "forget ",
    "don't forget",
];

const CONVERSATION_PHRASES: &[&str] = &[
    "co jsem rikal",
    "co jsem psal",
    "co jsi rikal",
    "co jsi psal",
    "predchozi odpoved",
    "tvoje odpoved",
    "tva odpoved",
    "vyse",
    "predtim jsi",
    "v predchozi",
    "zopakuj",
    "shrn to",
    "shrn nasi",
    "what did i say",
    "what did you say",
    "your previous",
    "you said",
    "above",
    "summarize our",
    "earlier you",
];

/// Words that on their own mean the answer depends on current information.
const STRONG_WORDS: &[&str] = &[
    "zpravy",
    "zpravach",
    "novinky",
    "pocasi",
    "predpoved",
    "cena",
    "ceny",
    "cenu",
    "cenou",
    "cenach",
    "zdrazeni",
    "vysledky",
    "vysledek",
    "skore",
    "news",
    "headlines",
    "weather",
    "forecast",
    "price",
    "prices",
    "pricing",
    "stock",
    "stocks",
    "score",
    "scores",
    "standings",
    "latest",
    "newest",
    "current",
    "currently",
    "trending",
];

/// Stems for inflected Czech words with the same meaning.
const STRONG_STEMS: &[&str] = &["aktualn", "nejnovejs", "soucasn", "nedavn", "posledni vyd"];

const STRONG_PHRASES: &[&str] = &[
    "kolik stoji",
    "kolik ted stoji",
    "kdy vyjde",
    "kdy vysel",
    "kdy vysla",
    "co je noveho",
    "jak dopadl",
    "jak dopadla",
    "jak dopadlo",
    "kdo vyhral",
    "jizdni rad",
    "oteviraci doba",
    "smenny kurz",
    "kurz eura",
    "kurz eur",
    "kurz dolaru",
    "kurz bitcoinu",
    "exchange rate",
    "release date",
    "how much is",
    "how much does",
    "what's new",
    "who won",
    "opening hours",
];

/// Words that suggest time sensitivity but are common in small talk.
const WEAK_WORDS: &[&str] = &[
    "dnes",
    "dnesni",
    "dneska",
    "vcera",
    "vcerejsi",
    "zitra",
    "zitrejsi",
    "letos",
    "ted",
    "tento",
    "tyden",
    "vikend",
    "mesic",
    "verze",
    "verzi",
    "vydani",
    "aktualizace",
    "update",
    "release",
    "released",
    "program",
    "rozpis",
    "kdy",
    "today",
    "tonight",
    "tomorrow",
    "yesterday",
    "now",
    "week",
    "weekend",
    "version",
    "schedule",
    "when",
    "upcoming",
    "new",
];

/// Leading words removed from the query ("vyhledej mi na internetu ...").
const QUERY_FILLER: &[&str] = &[
    "prosim",
    "prosimte",
    "vyhledej",
    "vyhledejte",
    "vyhledat",
    "najdi",
    "najdete",
    "hledej",
    "zjisti",
    "podivej",
    "mrkni",
    "se",
    "mi",
    "na",
    "internetu",
    "internet",
    "webu",
    "web",
    "netu",
    "google",
    "googli",
    "vygoogli",
    "please",
    "search",
    "for",
    "the",
    "look",
    "up",
    "online",
    "check",
    "can",
    "you",
    "a",
];

const MAX_QUERY_CHARS: usize = 200;

/// Classifies `message`. `previous_user_message` lets short follow-ups
/// ("a kolik to stojí?") borrow the subject of the previous question.
pub fn decide(message: &str, previous_user_message: Option<&str>) -> SearchDecision {
    let folded = fold(message);
    let tokens = words(&folded);

    if has_phrase(&folded, EXPLICIT_PHRASES) {
        return search(message, previous_user_message, "explicit_request");
    }
    if has_phrase(&folded, MEMORY_PHRASES) {
        return SearchDecision::Skip("memory_command");
    }
    if has_phrase(&folded, CONVERSATION_PHRASES) {
        return SearchDecision::Skip("conversation_reference");
    }
    if crate::text::is_smalltalk(&folded) {
        return SearchDecision::Skip("smalltalk");
    }

    let strong = tokens.iter().any(|w| STRONG_WORDS.contains(w))
        || has_stem(&tokens, STRONG_STEMS)
        || has_phrase(&folded, STRONG_PHRASES)
        || mentions_recent_year(&tokens);
    let weak = tokens.iter().filter(|w| WEAK_WORDS.contains(w)).count();

    if strong {
        search(message, previous_user_message, "time_sensitive")
    } else if weak >= 2 {
        search(message, previous_user_message, "time_hints")
    } else {
        SearchDecision::Skip("no_external_need")
    }
}

fn mentions_recent_year(tokens: &[&str]) -> bool {
    let current = crate::clock::current_year();
    tokens.iter().any(|w| {
        w.len() == 4
            && w.parse::<i32>()
                .is_ok_and(|year| year >= current - 1 && year <= current + 2)
    })
}

fn search(message: &str, previous: Option<&str>, reason: &'static str) -> SearchDecision {
    let mut query = clean_query(message);
    if query.split_whitespace().count() <= 4 {
        if let Some(previous) = previous.map(clean_query).filter(|p| !p.is_empty()) {
            query = format!("{previous} {query}");
        }
    }
    if query.trim().is_empty() {
        return SearchDecision::Skip("empty_query");
    }
    SearchDecision::Search {
        query: crate::text::truncate_chars(query.trim(), MAX_QUERY_CHARS),
        reason,
    }
}

fn clean_query(message: &str) -> String {
    let mut parts = message.split_whitespace().skip_while(|word| {
        let folded = fold(word.trim_matches(|c: char| !c.is_alphanumeric()));
        folded.is_empty() || QUERY_FILLER.contains(&folded.as_str())
    });
    let mut query = parts.next().map(str::to_string).unwrap_or_default();
    for part in parts {
        query.push(' ');
        query.push_str(part);
    }
    query
        .trim_end_matches(|c: char| c == '?' || c == '.' || c == '!')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn searches(message: &str) -> bool {
        matches!(decide(message, None), SearchDecision::Search { .. })
    }

    #[test]
    fn does_not_search_ordinary_messages() {
        for message in [
            "Ahoj",
            "Dobrý den, Jarvisi",
            "Jak se dnes máš?",
            "Zapamatuj si, že preferuji Neovim.",
            "Co jsem říkal o tom serveru?",
            "Vysvětli mi, jak funguje borrow checker v Rustu.",
            "Napiš funkci, která seřadí pole.",
            "Proč je obloha modrá?",
            "Můžeš to shrnout?",
            "remember that I use Arch Linux",
            "thanks!",
        ] {
            assert!(!searches(message), "unexpected search for {message:?}");
        }
    }

    #[test]
    fn searches_when_current_information_is_needed() {
        for message in [
            "Jaké jsou dnešní zprávy?",
            "Kolik stojí RTX 5090?",
            "Jaká je nejnovější verze Rustu?",
            "Jaké bude zítra počasí v Brně?",
            "Kdy dnes hraje Sparta?",
            "Vyhledej na internetu recenze Framework laptopu",
            "What is the latest Ollama release?",
            "search for axum 0.8 migration guide",
            "Kdo vyhrál včerejší zápas?",
            "Aktuální kurz eura",
        ] {
            assert!(searches(message), "expected search for {message:?}");
        }
    }

    #[test]
    fn cleans_command_words_from_query() {
        assert_eq!(
            decide("Vyhledej mi na internetu recenze Framework laptopu?", None),
            SearchDecision::Search {
                query: "recenze Framework laptopu".into(),
                reason: "explicit_request",
            }
        );
    }

    #[test]
    fn short_follow_up_borrows_previous_subject() {
        match decide("A aktuální cena?", Some("Co je Framework Laptop 16?")) {
            SearchDecision::Search { query, .. } => {
                assert_eq!(query, "Co je Framework Laptop 16 aktuální cena")
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
