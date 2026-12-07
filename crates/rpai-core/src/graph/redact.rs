//! Removes secrets before anything is written to long-term memory.

use regex::Regex;
use std::sync::OnceLock;

const MASK: &str = "[redacted]";

fn patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(-----END [A-Z ]*PRIVATE KEY-----|$)",
            r"\bsk-[A-Za-z0-9_\-]{16,}",
            r"\bgh[pousr]_[A-Za-z0-9]{20,}",
            r"\bAKIA[0-9A-Z]{16}\b",
            r"\bxox[abprs]-[A-Za-z0-9-]{10,}",
            r"\beyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}",
            r"(?i)\bbearer\s+[A-Za-z0-9._\-]{16,}",
            r#"(?i)\b(password|passwd|pwd|passphrase|heslo|token|secret|api[_\- ]?key|apikey|klíč|klic)\b\s*(is|je|:|=)?\s*["']?[^\s"',;]{4,}"#,
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

fn luhn(digits: &str) -> bool {
    let mut sum = 0;
    let mut double = false;
    for c in digits.chars().rev() {
        let Some(mut d) = c.to_digit(10) else {
            return false;
        };
        if double {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
        double = !double;
    }
    sum % 10 == 0 && !digits.is_empty()
}

fn mask_cards(text: &str) -> (String, bool) {
    static CARD: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(card) = CARD
        .get_or_init(|| Regex::new(r"\b(?:\d[ \-]?){13,19}\b").ok())
        .as_ref()
    else {
        return (text.to_string(), false);
    };
    let mut changed = false;
    let out = card.replace_all(text, |caps: &regex::Captures<'_>| {
        let raw = &caps[0];
        let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
        if (13..=19).contains(&digits.len()) && luhn(&digits) {
            changed = true;
            MASK.to_string()
        } else {
            raw.to_string()
        }
    });
    (out.into_owned(), changed)
}

/// Returns the text with secrets masked and whether anything was masked.
pub fn redact(text: &str) -> (String, bool) {
    let mut out = text.to_string();
    let mut changed = false;
    for pattern in patterns() {
        if pattern.is_match(&out) {
            out = pattern.replace_all(&out, MASK).into_owned();
            changed = true;
        }
    }
    let (out, cards) = mask_cards(&out);
    (out, changed || cards)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_keys_and_passwords() {
        for secret in [
            "my key is sk-abcdefghijklmnopqrstuvwx",
            "password = hunter2222",
            "heslo: tajneheslo123",
            "token ghp_abcdefghijklmnopqrstuvwxyz0123",
            "Authorization: Bearer abcdefghijklmnop12345678",
            "AKIAABCDEFGHIJKLMNOP",
        ] {
            let (out, changed) = redact(secret);
            assert!(changed, "{secret}");
            assert!(out.contains(MASK), "{out}");
        }
    }

    #[test]
    fn masks_only_valid_card_numbers() {
        let (out, changed) = redact("card 4111 1111 1111 1111 expires soon");
        assert!(changed);
        assert!(!out.contains("4111"));
        // Not a Luhn-valid number: left alone.
        let (out, changed) = redact("order 1234 5678 9012 3456");
        assert!(!changed, "{out}");
    }

    #[test]
    fn leaves_normal_text() {
        let (out, changed) = redact("Roman prefers Arch Linux and works on rpai in Rust.");
        assert!(!changed);
        assert_eq!(out, "Roman prefers Arch Linux and works on rpai in Rust.");
    }
}
