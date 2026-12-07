//! Incremental newline-delimited JSON framing for Ollama streams.
//!
//! Network chunks do not respect line boundaries: one chunk may contain
//! several objects, half an object, or end in the middle of a multi-byte
//! UTF-8 character. The decoder keeps the unterminated tail between pushes and
//! only hands out complete lines. Splitting on the `\n` byte is UTF-8 safe
//! because that byte never occurs inside a multi-byte sequence.

#[derive(Default)]
pub struct NdjsonDecoder {
    buffer: Vec<u8>,
    /// Bytes at the start of `buffer` already known to contain no newline.
    scanned: usize,
}

impl NdjsonDecoder {
    /// Appends a network chunk and returns every complete, non-blank line.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(bytes);
        let mut lines = Vec::new();
        let mut start = 0;
        let mut cursor = self.scanned;

        while let Some(offset) = self.buffer[cursor..].iter().position(|b| *b == b'\n') {
            let end = cursor + offset;
            push_non_blank(&mut lines, &self.buffer[start..end]);
            start = end + 1;
            cursor = start;
        }

        self.buffer.drain(..start);
        self.scanned = self.buffer.len();
        lines
    }

    /// Returns the final unterminated line, if any, once the stream has ended.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        let rest = std::mem::take(&mut self.buffer);
        self.scanned = 0;
        let mut lines = Vec::new();
        push_non_blank(&mut lines, &rest);
        lines.pop()
    }
}

fn push_non_blank(lines: &mut Vec<Vec<u8>>, line: &[u8]) {
    let trimmed = line.trim_ascii();
    if !trimmed.is_empty() {
        lines.push(trimmed.to_vec());
    }
}

#[cfg(test)]
mod tests {
    use super::NdjsonDecoder;

    fn text(lines: Vec<Vec<u8>>) -> Vec<String> {
        lines
            .into_iter()
            .map(|l| String::from_utf8(l).unwrap())
            .collect()
    }

    #[test]
    fn multiple_objects_in_one_chunk() {
        let mut decoder = NdjsonDecoder::default();
        let lines = decoder.push(b"{\"a\":1}\n{\"b\":2}\n");
        assert_eq!(text(lines), vec!["{\"a\":1}", "{\"b\":2}"]);
        assert!(decoder.finish().is_none());
    }

    #[test]
    fn object_split_across_chunks() {
        let mut decoder = NdjsonDecoder::default();
        assert!(decoder.push(b"{\"message\":{\"con").is_empty());
        assert!(decoder.push(b"tent\":\"x\"}").is_empty());
        let lines = decoder.push(b"}\n{\"done\"");
        assert_eq!(text(lines), vec!["{\"message\":{\"content\":\"x\"}}"]);
        assert_eq!(decoder.finish().unwrap(), b"{\"done\"");
    }

    #[test]
    fn multibyte_character_split_across_chunks() {
        let bytes = "{\"t\":\"ř\"}\n".as_bytes();
        let split = bytes.iter().position(|b| *b >= 0x80).unwrap() + 1;
        let mut decoder = NdjsonDecoder::default();
        assert!(decoder.push(&bytes[..split]).is_empty());
        assert_eq!(text(decoder.push(&bytes[split..])), vec!["{\"t\":\"ř\"}"]);
    }

    #[test]
    fn final_unterminated_line_and_blank_lines() {
        let mut decoder = NdjsonDecoder::default();
        assert_eq!(
            text(decoder.push(b"\r\n\n{\"x\":1}\r\n")),
            vec!["{\"x\":1}"]
        );
        assert!(decoder.push(b"{\"done\":true}").is_empty());
        assert_eq!(decoder.finish().unwrap(), b"{\"done\":true}");
        assert!(decoder.finish().is_none());
    }
}
