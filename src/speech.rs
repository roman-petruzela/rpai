//! Turns streamed Markdown into speakable sentences.
//!
//! Text arrives token by token. Complete sentences are released as soon as
//! the character after a sentence end is known, so speech can start long
//! before generation finishes. Code blocks, URLs, citation markers and
//! Markdown syntax are removed; abbreviations, initials and Czech ordinals
//! ("1. ledna") do not end a sentence.

const ABBREVIATIONS: &[&str] = &[
    "např", "tzn", "tj", "atd", "apod", "resp", "mj", "tzv", "př", "č", "str", "cca", "min", "max",
    "ing", "mgr", "dr", "doc", "prof", "sv", "st", "ul", "kč", "hod", "popř", "vs", "e.g", "i.e",
    "etc", "mr", "mrs", "ms", "approx",
];

/// Splits overly long sentences so speech does not stall on one segment.
const MAX_SEGMENT_CHARS: usize = 260;
const MIN_SPLIT_CHARS: usize = 100;
const CLOSERS: &[char] = &['"', '\'', ')', ']', '»', '“', '”', '’'];

#[derive(Default)]
pub struct Segmenter {
    /// The current, possibly incomplete, line of raw text.
    line: String,
    /// Byte offset in `line` up to which text was already released.
    released: usize,
    in_code_block: bool,
}

impl Segmenter {
    pub fn push(&mut self, token: &str) -> Vec<String> {
        let mut sentences = Vec::new();
        for c in token.chars() {
            if c == '\n' {
                self.finish_line(&mut sentences);
            } else {
                self.line.push(c);
            }
        }
        self.release_complete(&mut sentences, false);
        sentences
    }

    pub fn finish(mut self) -> Vec<String> {
        let mut sentences = Vec::new();
        self.finish_line(&mut sentences);
        sentences
    }

    fn is_fence(&self) -> bool {
        let start = self.line.trim_start();
        start.starts_with("```") || start.starts_with("~~~")
    }

    /// A partial line might still turn out to be a code fence.
    fn may_become_fence(&self) -> bool {
        let start = self.line.trim_start();
        start.len() < 3 && (start.starts_with('`') || start.starts_with('~'))
    }

    fn finish_line(&mut self, out: &mut Vec<String>) {
        if self.is_fence() {
            self.in_code_block = !self.in_code_block;
        } else if !self.in_code_block {
            self.release_complete(out, true);
        }
        self.line.clear();
        self.released = 0;
    }

    fn release_complete(&mut self, out: &mut Vec<String>, line_complete: bool) {
        if self.in_code_block || self.is_fence() || self.may_become_fence() {
            return;
        }
        loop {
            let pending = &self.line[self.released..];
            match find_boundary(pending).or_else(|| long_split(pending)) {
                Some(end) => {
                    push_clean(out, &pending[..end]);
                    self.released += end;
                }
                None => break,
            }
        }
        if line_complete {
            push_clean(out, &self.line[self.released..]);
            self.released = self.line.len();
        }
    }
}

fn push_clean(out: &mut Vec<String>, raw: &str) {
    let cleaned = clean(raw);
    if cleaned.chars().filter(|c| c.is_alphanumeric()).count() >= 2 {
        out.push(cleaned);
    }
}

/// Returns the byte index just past the first certain sentence end.
fn find_boundary(text: &str) -> Option<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (i, &(_, c)) in chars.iter().enumerate() {
        if !matches!(c, '.' | '!' | '?' | '…') {
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && CLOSERS.contains(&chars[j].1) {
            j += 1;
        }
        // Need the following whitespace and the next visible character.
        if j >= chars.len() || !chars[j].1.is_whitespace() {
            continue;
        }
        let next = chars[j..]
            .iter()
            .map(|&(_, c)| c)
            .find(|c| !c.is_whitespace());
        let Some(next) = next else { return None };
        if c == '.' && !period_ends_sentence(&text[..chars[i].0], next) {
            continue;
        }
        if next.is_lowercase() {
            continue;
        }
        return Some(chars[j].0);
    }
    None
}

fn period_ends_sentence(before: &str, next: char) -> bool {
    let word = before
        .rsplit(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("");
    let lower = word.to_lowercase();
    if ABBREVIATIONS.contains(&lower.as_str()) {
        return false;
    }
    // Initials such as "J. Novák".
    if word.chars().count() == 1 && word.chars().all(char::is_uppercase) {
        return false;
    }
    // Czech ordinals: "1. ledna", "21. století".
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_digit()) && !next.is_uppercase() {
        return false;
    }
    true
}

/// For very long sentences, splits after a comma or semicolon.
fn long_split(text: &str) -> Option<usize> {
    if text.chars().count() < MAX_SEGMENT_CHARS {
        return None;
    }
    let limit = text
        .char_indices()
        .nth(MAX_SEGMENT_CHARS)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let window = &text[..limit];
    window
        .rfind([',', ';', ':'])
        .filter(|&i| i >= MIN_SPLIT_CHARS)
        .map(|i| i + 1)
        // Never split at 0: that would release nothing and loop forever.
        .or_else(|| window.rfind(' ').filter(|&i| i > 0))
}

/// Removes Markdown and other unspeakable content from a text fragment.
pub fn clean(raw: &str) -> String {
    let mut text = raw.trim().to_string();

    // Line-start Markdown: headings, quotes, list markers.
    loop {
        let trimmed = text.trim_start();
        let stripped = trimmed
            .strip_prefix('#')
            .or_else(|| trimmed.strip_prefix('>'))
            .or_else(|| trimmed.strip_prefix("- "))
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "));
        match stripped {
            Some(rest) => text = rest.to_string(),
            None => break,
        }
    }

    let text = replace_links(&text);
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        let bare =
            word.trim_matches(|c: char| CLOSERS.contains(&c) || c == '(' || c == '<' || c == '>');
        if bare.starts_with("http://") || bare.starts_with("https://") || bare.starts_with("www.") {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }

    let out = remove_citations(&out);
    out.replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace(['*', '`', '|'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `[text](url)` becomes `text`.
fn replace_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find("](") else { break };
        let Some(end) = after[close + 2..].find(')') else {
            break;
        };
        out.push_str(&rest[..open]);
        out.push_str(&after[..close]);
        rest = &after[close + 2 + end + 1..];
    }
    out.push_str(rest);
    out
}

/// Removes citation markers like `[1]` or `[2, 3]`.
fn remove_citations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        match after.find(']') {
            Some(close)
                if close > 0
                    && after[..close]
                        .chars()
                        .all(|c| c.is_ascii_digit() || c == ',' || c == ' ') =>
            {
                out.push_str(rest[..open].trim_end());
                rest = &after[close + 1..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(tokens: &[&str]) -> Vec<String> {
        let mut segmenter = Segmenter::default();
        let mut out = Vec::new();
        for token in tokens {
            out.extend(segmenter.push(token));
        }
        out.extend(segmenter.finish());
        out
    }

    #[test]
    fn releases_sentences_while_streaming() {
        let mut segmenter = Segmenter::default();
        assert!(segmenter.push("Dobrý den. Jak").len() == 1);
        assert!(segmenter.push(" se máte?").is_empty());
        assert_eq!(segmenter.push(" Dobře"), vec!["Jak se máte?"]);
        assert_eq!(segmenter.finish(), vec!["Dobře"]);
    }

    #[test]
    fn handles_abbreviations_ordinals_and_initials() {
        assert_eq!(
            segment(&[
                "Vyšlo 1. ledna, např. v Praze. Napsal to J. Novák atd. a pak skončil. Konec."
            ]),
            vec![
                "Vyšlo 1. ledna, např. v Praze.",
                "Napsal to J. Novák atd. a pak skončil.",
                "Konec.",
            ]
        );
        assert_eq!(
            segment(&["Verze 3.14 je venku. Ano."]),
            vec!["Verze 3.14 je venku.", "Ano."]
        );
    }

    #[test]
    fn skips_code_markdown_and_urls() {
        let text = "## Postup\n- **Nainstaluj** `ripgrep` podle [návodu](https://x.y/z).\n```bash\nsudo pacman -S ripgrep\n```\nViz https://example.com [1]. Hotovo.";
        assert_eq!(
            segment(&[text]),
            vec![
                "Postup",
                "Nainstaluj ripgrep podle návodu.",
                "Viz.",
                "Hotovo."
            ]
        );
    }

    #[test]
    fn code_fence_split_across_tokens() {
        assert_eq!(
            segment(&[
                "Příklad:\n`",
                "``",
                "rust\nfn main() {}\n``",
                "`\nTo je vše."
            ]),
            vec!["Příklad:", "To je vše."]
        );
    }

    #[test]
    fn splits_very_long_sentences() {
        let long = format!("{}, {}.", "slovo ".repeat(30), "další ".repeat(30));
        let parts = segment(&[&long]);
        assert!(parts.len() >= 2);
        assert!(parts.iter().all(|p| p.chars().count() <= MAX_SEGMENT_CHARS));
    }
}
