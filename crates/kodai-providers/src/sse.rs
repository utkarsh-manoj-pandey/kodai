//! Bounded Server-Sent Events (SSE) parser for streaming LLM responses.

use crate::types::ProviderError;

/// Maximum buffered bytes allowed for an incomplete SSE line/event (1 MiB).
pub const MAX_SSE_BUFFER_BYTES: usize = 1024 * 1024;

/// A parsed SSE event (`data:` lines joined by `\n`, or `[DONE]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseFrame {
    /// JSON payload string from `data:` line(s).
    Data(String),
    /// Terminal `data: [DONE]` marker.
    Done,
}

/// Incremental UTF-8 decoder that buffers trailing partial multi-byte sequences across TCP chunks
/// in a fixed 4-byte stack array so characters split on packet boundaries are never corrupted
/// into `U+FFFD` and oversized chunks never retain heap allocations.
#[derive(Debug, Default)]
pub struct Utf8ChunkDecoder {
    pending: [u8; 4],
    pending_len: usize,
}

impl Utf8ChunkDecoder {
    /// Create a new decoder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Push raw bytes from a network chunk and return the newly decoded valid UTF-8 text.
    pub fn push(&mut self, bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().saturating_add(self.pending_len));
        let mut rest = bytes;

        if self.pending_len > 0 {
            let mut scratch = [0_u8; 4];
            let prev_len = self.pending_len;
            scratch[..prev_len].copy_from_slice(&self.pending[..prev_len]);
            let take = (scratch.len() - prev_len).min(rest.len());
            scratch[prev_len..prev_len + take].copy_from_slice(&rest[..take]);
            let scratch_len = prev_len + take;

            match std::str::from_utf8(&scratch[..scratch_len]) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending_len = 0;
                    rest = &rest[take..];
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        if let Ok(valid) = std::str::from_utf8(&scratch[..valid_len]) {
                            out.push_str(valid);
                        }
                        if valid_len >= prev_len {
                            self.pending_len = 0;
                            rest = &rest[valid_len - prev_len..];
                        } else {
                            self.pending.copy_within(valid_len..prev_len, 0);
                            self.pending_len = prev_len - valid_len;
                            return out;
                        }
                    } else {
                        match err.error_len() {
                            Some(bad_len) => {
                                out.push('\u{FFFD}');
                                if bad_len >= prev_len {
                                    self.pending_len = 0;
                                    rest = &rest[bad_len - prev_len..];
                                } else {
                                    self.pending.copy_within(bad_len..prev_len, 0);
                                    self.pending_len = prev_len - bad_len;
                                    return out;
                                }
                            }
                            None => {
                                // Still an incomplete UTF-8 sequence (at most 3 bytes).
                                if scratch_len < self.pending.len() {
                                    self.pending[..scratch_len]
                                        .copy_from_slice(&scratch[..scratch_len]);
                                    self.pending_len = scratch_len;
                                } else {
                                    out.push('\u{FFFD}');
                                    self.pending_len = 0;
                                }
                                return out;
                            }
                        }
                    }
                }
            }
        }

        let mut combined = rest;
        loop {
            match std::str::from_utf8(combined) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        if let Ok(valid) = std::str::from_utf8(&combined[..valid_len]) {
                            out.push_str(valid);
                        }
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            out.push('\u{FFFD}');
                            combined = &combined[valid_len + bad_len..];
                        }
                        None => {
                            let tail = &combined[valid_len..];
                            if tail.len() < self.pending.len() {
                                self.pending[..tail.len()].copy_from_slice(tail);
                                self.pending_len = tail.len();
                            } else {
                                // Valid incomplete UTF-8 prefixes are at most 3 bytes.
                                out.push('\u{FFFD}');
                            }
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    /// Flush any leftover bytes at EOF, returning an error if a truncated multi-byte
    /// UTF-8 sequence remained buffered.
    pub fn try_finish(&mut self) -> Result<String, ProviderError> {
        if self.pending_len == 0 {
            Ok(String::new())
        } else {
            self.pending_len = 0;
            Err(ProviderError::Parse {
                message: "incomplete UTF-8 byte sequence at end of SSE stream".to_string(),
            })
        }
    }

    /// Flush any leftover bytes at EOF using lossy replacement.
    pub fn finish(&mut self) -> String {
        if self.pending_len == 0 {
            String::new()
        } else {
            let len = self.pending_len;
            self.pending_len = 0;
            String::from_utf8_lossy(&self.pending[..len]).into_owned()
        }
    }
}

/// Incremental, bounded SSE parser handling arbitrary chunk boundaries.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: String,
    data_lines: Vec<String>,
    data_lines_bytes: usize,
}

impl SseParser {
    /// Create a new SSE parser.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a UTF-8 chunk and extract all complete [`SseFrame`]s.
    pub fn push_chunk(&mut self, chunk: &str) -> Result<Vec<SseFrame>, ProviderError> {
        if self.buffer.len().saturating_add(chunk.len()) > MAX_SSE_BUFFER_BYTES {
            self.reset_on_error();
            return Err(ProviderError::Parse {
                message: format!(
                    "SSE buffer exceeded maximum of {MAX_SSE_BUFFER_BYTES} bytes without an event delimiter"
                ),
            });
        }

        self.buffer.push_str(chunk);
        let mut frames = Vec::new();
        let mut start = 0;

        while let Some(rel_pos) = self.buffer[start..].find('\n') {
            let nl_pos = start + rel_pos;
            let raw_line = &self.buffer[start..nl_pos];
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            start = nl_pos + 1;
            if let Err(err) = Self::process_line(
                line,
                &mut self.data_lines,
                &mut self.data_lines_bytes,
                &mut frames,
            ) {
                self.reset_on_error();
                return Err(err);
            }
        }

        if start > 0 {
            self.buffer.drain(..start);
        }

        Ok(frames)
    }

    /// Flush any remaining buffered data at EOF, returning an error if buffered `data:`
    /// lines exceed [`MAX_SSE_BUFFER_BYTES`].
    pub fn try_finish(&mut self) -> Result<Vec<SseFrame>, ProviderError> {
        let mut frames = Vec::new();
        if !self.buffer.is_empty() {
            let trailing = std::mem::take(&mut self.buffer);
            let line = trailing.strip_suffix('\r').unwrap_or(&trailing);
            if let Err(err) = Self::process_line(
                line,
                &mut self.data_lines,
                &mut self.data_lines_bytes,
                &mut frames,
            ) {
                self.reset_on_error();
                return Err(err);
            }
        }
        self.flush_event(&mut frames);
        Ok(frames)
    }

    /// Flush any remaining buffered data at EOF, dropping events that exceed the cap.
    pub fn finish(&mut self) -> Vec<SseFrame> {
        self.try_finish().unwrap_or_default()
    }

    fn reset_on_error(&mut self) {
        self.buffer = String::new();
        self.data_lines = Vec::new();
        self.data_lines_bytes = 0;
    }

    fn process_line(
        line: &str,
        data_lines: &mut Vec<String>,
        data_lines_bytes: &mut usize,
        frames: &mut Vec<SseFrame>,
    ) -> Result<(), ProviderError> {
        if line.is_empty() {
            Self::flush_event_parts(data_lines, data_lines_bytes, frames);
            return Ok(());
        }
        // Keep-alive / comment line
        if line.starts_with(':') {
            return Ok(());
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            let sep = usize::from(!data_lines.is_empty());
            let next_bytes = data_lines_bytes
                .saturating_add(sep)
                .saturating_add(payload.len());
            if next_bytes > MAX_SSE_BUFFER_BYTES {
                return Err(ProviderError::Parse {
                    message: format!(
                        "SSE event data exceeded maximum of {MAX_SSE_BUFFER_BYTES} bytes without an event delimiter"
                    ),
                });
            }
            *data_lines_bytes = next_bytes;
            data_lines.push(payload.to_string());
        }
        // Other fields (`event:`, `id:`, `retry:`) are ignored for OpenAI SSE.
        Ok(())
    }

    fn flush_event(&mut self, frames: &mut Vec<SseFrame>) {
        Self::flush_event_parts(&mut self.data_lines, &mut self.data_lines_bytes, frames);
    }

    fn flush_event_parts(
        data_lines: &mut Vec<String>,
        data_lines_bytes: &mut usize,
        frames: &mut Vec<SseFrame>,
    ) {
        if data_lines.is_empty() {
            return;
        }
        let joined = data_lines.join("\n");
        data_lines.clear();
        *data_lines_bytes = 0;
        if joined.trim() == "[DONE]" {
            frames.push(SseFrame::Done);
        } else {
            frames.push(SseFrame::Data(joined));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chunked_and_multiline_events_and_done() {
        let mut parser = SseParser::new();

        let f1 = parser
            .push_chunk(": keepalive\n\ndata: {\"a\":")
            .expect("chunk 1");
        assert!(f1.is_empty());

        let f2 = parser
            .push_chunk("1}\n\ndata: line1\ndata: line2\n\ndata: [DONE]\n\n")
            .expect("chunk 2");

        assert_eq!(
            f2,
            vec![
                SseFrame::Data("{\"a\":1}".to_string()),
                SseFrame::Data("line1\nline2".to_string()),
                SseFrame::Done,
            ]
        );
    }

    #[test]
    fn enforces_max_sse_buffer_cap() {
        let mut parser = SseParser::new();
        let huge = "a".repeat(MAX_SSE_BUFFER_BYTES + 1);
        let err = parser.push_chunk(&huge).expect_err("must enforce cap");
        assert!(err.to_string().contains("exceeded maximum"));
    }

    #[test]
    fn enforces_max_sse_data_lines_cap_across_chunks() {
        let mut parser = SseParser::new();
        let line = format!("data: {}\n", "x".repeat(64 * 1024));
        let mut saw_err = false;
        for _ in 0..20 {
            if let Err(err) = parser.push_chunk(&line) {
                assert!(err.to_string().contains("exceeded maximum"));
                saw_err = true;
                break;
            }
        }
        assert!(saw_err, "accumulated data: lines must trigger cap");
        assert_eq!(parser.data_lines_bytes, 0);
        assert!(parser.data_lines.is_empty());
    }

    #[test]
    fn utf8_decoder_preserves_multibyte_chars_across_chunks() {
        let s = "hello — 🚀 world";
        let b = s.as_bytes();
        let mut dec = Utf8ChunkDecoder::new();
        let mut out = String::new();
        for chunk in b.chunks(2) {
            out.push_str(&dec.push(chunk));
        }
        out.push_str(&dec.try_finish().expect("clean eof"));
        assert_eq!(out, s);
    }

    #[test]
    fn utf8_decoder_handles_oversized_chunk_and_flags_truncated_eof() {
        let mut dec = Utf8ChunkDecoder::new();
        let mut chunk = vec![b'a'; 128 * 1024];
        let emoji = "🚀".as_bytes();
        chunk.extend_from_slice(&emoji[..2]);

        let first = dec.push(&chunk);
        assert_eq!(first.len(), 128 * 1024);
        assert_eq!(dec.pending_len, 2);

        // Completing the emoji yields only the emoji cleanly.
        let second = dec.push(&emoji[2..]);
        assert_eq!(second, "🚀");
        assert_eq!(dec.pending_len, 0);

        // Truncated UTF-8 at EOF is reported by try_finish().
        assert!(dec.push(&emoji[..3]).is_empty());
        assert!(dec.try_finish().is_err());
    }
}
