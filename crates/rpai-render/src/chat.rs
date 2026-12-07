//! Chat transcript with word wrapping, drawn as a HUD panel.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug)]
pub struct ChatMsg {
    pub role: Role,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Header(Role),
    Text,
    Code,
}

#[derive(Default)]
pub struct ChatLog {
    pub msgs: Vec<ChatMsg>,
    /// Lines scrolled up from the bottom.
    pub scroll: usize,
    streaming: bool,
}

impl ChatLog {
    pub fn push_user(&mut self, text: impl Into<String>) {
        self.msgs.push(ChatMsg {
            role: Role::User,
            text: text.into(),
        });
        self.streaming = false;
        self.scroll = 0;
    }

    pub fn push_assistant(&mut self, text: impl Into<String>) {
        self.msgs.push(ChatMsg {
            role: Role::Assistant,
            text: text.into(),
        });
        self.streaming = false;
    }

    /// Appends streamed text to the answer in progress.
    pub fn push_token(&mut self, text: &str) {
        if !self.streaming {
            self.msgs.push(ChatMsg {
                role: Role::Assistant,
                text: String::new(),
            });
            self.streaming = true;
        }
        if let Some(last) = self.msgs.last_mut() {
            last.text.push_str(text);
        }
    }

    pub fn finish(&mut self) {
        self.streaming = false;
    }

    pub fn clear(&mut self) {
        self.msgs.clear();
        self.scroll = 0;
        self.streaming = false;
    }

    pub fn last_assistant(&self) -> Option<&str> {
        self.msgs
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant)
            .map(|m| m.text.as_str())
    }

    /// Wrapped lines for a panel `width` characters wide.
    pub fn lines(&self, width: usize) -> Vec<(LineKind, String)> {
        let width = width.max(8);
        let mut out = Vec::new();
        for msg in &self.msgs {
            out.push((LineKind::Header(msg.role), String::new()));
            let mut in_code = false;
            for raw in msg.text.lines() {
                if raw.trim_start().starts_with("```") {
                    in_code = !in_code;
                    continue;
                }
                if in_code {
                    out.push((LineKind::Code, raw.chars().take(width).collect()));
                } else {
                    for line in wrap(raw, width) {
                        out.push((LineKind::Text, line));
                    }
                }
            }
        }
        out
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.scroll = (self.scroll as isize + delta).max(0) as usize;
    }
}

/// Greedy word wrap that also splits words longer than the width.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut len = 0usize;
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        let mut wl = word.chars().count();
        while wl > width {
            if len > 0 {
                lines.push(std::mem::take(&mut line));
                len = 0;
            }
            let head: String = word.chars().take(width).collect();
            word = word.chars().skip(width).collect();
            wl -= width;
            lines.push(head);
        }
        if len > 0 && len + 1 + wl > width {
            lines.push(std::mem::take(&mut line));
            len = 0;
        }
        if len > 0 {
            line.push(' ');
            len += 1;
        }
        line.push_str(&word);
        len += wl;
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words_and_long_tokens() {
        assert_eq!(wrap("aa bb cc", 5), vec!["aa bb", "cc"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("", 5), vec![""]);
    }

    #[test]
    fn streaming_appends_to_one_message() {
        let mut c = ChatLog::default();
        c.push_user("hi");
        c.push_token("Hel");
        c.push_token("lo");
        assert_eq!(c.msgs.len(), 2);
        assert_eq!(c.last_assistant(), Some("Hello"));
        c.finish();
        c.push_token("x");
        assert_eq!(c.msgs.len(), 3);
    }

    #[test]
    fn code_blocks_are_not_wrapped() {
        let mut c = ChatLog::default();
        c.push_assistant("a\n```\nlet x = 1;\n```\nb");
        let kinds: Vec<_> = c.lines(20).into_iter().map(|l| l.0).collect();
        assert_eq!(
            kinds,
            vec![
                LineKind::Header(Role::Assistant),
                LineKind::Text,
                LineKind::Code,
                LineKind::Text
            ]
        );
    }
}
