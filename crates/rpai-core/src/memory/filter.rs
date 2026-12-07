//! Cheap, deterministic checks that run before any model call.

use crate::text::{fold, has_phrase, words};

const REMEMBER_PHRASES: &[&str] = &[
    "zapamatuj",
    "pamatuj si",
    "nezapomen",
    "remember",
    "keep in mind",
    "mej na pameti",
];

const FORGET_PHRASES: &[&str] = &[
    "zapomen",
    "smaz si",
    "smaz z pameti",
    "vymaz z pameti",
    "uz si nepamatuj",
    "nepamatuj si",
    "forget",
    "delete from memory",
    "remove from memory",
    "stop remembering",
];

/// First-person words that suggest the user is stating something about
/// themselves, their work or their preferences.
const PERSONAL_WORDS: &[&str] = &[
    "jsem",
    "mam",
    "nemam",
    "pouzivam",
    "nepouzivam",
    "pracuji",
    "pracuju",
    "preferuji",
    "preferuju",
    "chci",
    "nechci",
    "planuji",
    "planuju",
    "delam",
    "vyvijim",
    "programuji",
    "programuju",
    "muj",
    "moje",
    "moji",
    "mym",
    "mymi",
    "bydlim",
    "studuji",
    "studuju",
    "jmenuji",
    "jmenuju",
    "rikej",
    "oslovuj",
    "nesnasim",
    "obvykle",
    "vzdycky",
    "zvykl",
    "zvykla",
    "radsi",
    "i",
    "im",
    "my",
    "mine",
    "we",
    "our",
    "prefer",
    "call",
];

const SECRET_WORDS: &[&str] = &[
    "heslo",
    "hesla",
    "heslem",
    "password",
    "passwords",
    "passwd",
    "passphrase",
    "apikey",
    "token",
    "secret",
    "pin",
    "otp",
    "2fa",
    "seed",
    "mnemonic",
    "cvv",
    "iban",
];

const SECRET_PHRASES: &[&str] = &[
    "api key",
    "api_key",
    "api-key",
    "private key",
    "privatni klic",
    "access key",
    "client_secret",
    "-----begin",
    "ssh-rsa",
    "ssh-ed25519",
    "bearer ",
    "authorization:",
    "rodne cislo",
    "cislo karty",
    "card number",
];

const SECRET_PREFIXES: &[&str] = &[
    "sk-",
    "ghp_",
    "gho_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "akia",
    "glpat-",
];

pub fn is_forget_request(message: &str) -> bool {
    let folded = fold(message);
    // "nezapomeň" / "don't forget" mean the opposite.
    has_phrase(&folded, FORGET_PHRASES)
        && !has_phrase(
            &folded,
            &["nezapomen", "don't forget", "dont forget", "do not forget"],
        )
}

fn is_remember_request(folded: &str) -> bool {
    has_phrase(folded, REMEMBER_PHRASES)
}

/// Detects text that looks like it contains credentials or secrets. Errs on
/// the side of caution: a false positive only means nothing is remembered.
pub fn contains_secret(text: &str) -> bool {
    let folded = fold(text);
    let tokens = words(&folded);
    if tokens.iter().any(|w| SECRET_WORDS.contains(w)) || has_phrase(&folded, SECRET_PHRASES) {
        return true;
    }
    text.split_whitespace().any(|raw| {
        let token = raw.trim_matches(|c: char| "\"'`,;()[]{}<>".contains(c));
        let lower = token.to_ascii_lowercase();
        SECRET_PREFIXES
            .iter()
            .any(|p| lower.starts_with(p) && token.len() >= p.len() + 12)
            || looks_random(token)
    })
}

/// Long tokens mixing letters and digits without being a URL or path are
/// typically keys, hashes or tokens.
fn looks_random(token: &str) -> bool {
    token.len() >= 28
        && !token.contains("://")
        && !token.contains('/')
        && token.chars().any(|c| c.is_ascii_digit())
        && token.chars().any(|c| c.is_ascii_alphabetic())
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_+=.".contains(c))
}

/// Removes content the user quoted or pasted (code blocks, quoted lines),
/// which must not be mistaken for facts about the user.
pub fn strip_quoted(message: &str) -> String {
    let mut kept = Vec::new();
    let mut in_fence = false;
    for line in message.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.starts_with('>') {
            continue;
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_string()
}

/// Returns `Ok(reason)` when the message is worth a curator call and
/// `Err(reason)` otherwise. Reasons are safe to log.
pub fn analysis_reason(message: &str) -> Result<&'static str, &'static str> {
    let cleaned = strip_quoted(message);
    if contains_secret(&cleaned) {
        return Err("possible_secret");
    }
    let folded = fold(&cleaned);
    if is_forget_request(&cleaned) {
        return Ok("forget_request");
    }
    if is_remember_request(&folded) {
        return Ok("remember_request");
    }
    let tokens = words(&folded);
    if tokens.len() < 4 {
        return Err("too_short");
    }
    if crate::text::is_smalltalk(&folded) {
        return Err("smalltalk");
    }
    if tokens.iter().any(|w| PERSONAL_WORDS.contains(w)) {
        Ok("personal_statement")
    } else {
        Err("no_personal_statement")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_secrets() {
        assert!(contains_secret("moje heslo je kocka123"));
        assert!(contains_secret("use key sk-proj-abcdefghijklmnop1234"));
        assert!(contains_secret(
            "token: 9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d2e1f0a"
        ));
        assert!(!contains_secret("Používám Neovim a Arch Linux."));
        assert!(!contains_secret(
            "https://github.com/ratatui/ratatui/blob/main/README.md"
        ));
    }

    #[test]
    fn selects_messages_worth_analyzing() {
        assert_eq!(
            analysis_reason("Zapamatuj si, že piju kávu bez cukru."),
            Ok("remember_request")
        );
        assert_eq!(
            analysis_reason("Zapomeň, co víš o mém editoru."),
            Ok("forget_request")
        );
        assert_eq!(
            analysis_reason("Pracuji na projektu JARVIS v Rustu."),
            Ok("personal_statement")
        );
        assert_eq!(
            analysis_reason("Nezapomeň, že mám rád Rust."),
            Ok("remember_request")
        );
        assert_eq!(analysis_reason("Ahoj"), Err("too_short"));
        assert_eq!(
            analysis_reason("Vysvětli mi, jak funguje TCP handshake."),
            Err("no_personal_statement")
        );
        assert_eq!(
            analysis_reason("Moje heslo k serveru je hunter2"),
            Err("possible_secret")
        );
    }

    #[test]
    fn strips_quoted_material() {
        let text = "Používám tohle:\n```\nI am a robot\n```\n> I live in Paris\nKonec";
        assert_eq!(strip_quoted(text), "Používám tohle:\nKonec");
    }
}
