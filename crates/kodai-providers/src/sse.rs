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

/// Maximum bytes buffered for an incomplete multi-byte UTF-8 sequence across TCP chunks.
const MAX_PENDING_UTF8: usize = 8;

/// Incremental UTF-8 decoder that buffers trailing partial multi-byte sequences across TCP chunks
/// so characters split on packet boundaries are never corrupted into `U+FFFD`.
#[derive(Debug, Default)]
pub struct Utf8ChunkDecoder {
    pending: Vec<u8>,
}

impl Utf8ChunkDecoder {
    /// Create a new decoder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Push raw bytes from a network chunk and return the newly decoded valid UTF-8 text.
    pub fn push(&mut self, bytes: &[u8]) -> String {
        let mut combined = if self.pending.is_empty() {
            bytes
        } else {
            self.pending.extend_from_slice(bytes);
            &self.pending
        };
        let mut out = String::with_capacity(combined.len());
        loop {
            match std::str::from_utf8(combined) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending.clear();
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
                            let tail = combined[valid_len..].to_vec();
                            if tail.len() <= MAX_PENDING_UTF8 {
                                self.pending = tail;
                            } else {
                                out.push('\u{FFFD}');
                                self.pending.clear();
                            }
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    /// Flush any leftover bytes at EOF.
    pub fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            String::new()
        } else {
            let leftover = std::mem::take(&mut self.pending);
            String::from_utf8_lossy(&leftover).into_owned()
        }
    }
}

/// Incremental, bounded SSE parser handling arbitrary chunk boundaries.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: String,
    data_lines: Vec<String>,
}

impl SseParser {
    /// Create a new SSE parser.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a UTF-8 chunk and extract all complete [`SseFrame`]s.
    pub fn push_chunk(&mut self, chunk: &str) -> Result<Vec<SseFrame>, ProviderError> {
        if self.buffer.len() + chunk.len() > MAX_SSE_BUFFER_BYTES {
            self.buffer.clear();
            self.data_lines.clear();
            return Err(ProviderError::Parse {
                message: format!(
                    "SSE buffer exceeded maximum of {MAX_SSE_BUFFER_BYTES} bytes without an event delimiter"
                ),
            });
        }

        self.buffer.push_str(chunk);
        let mut frames = Vec::new();

        while let Some(newline_pos) = self.buffer.find('\n') {
            let mut line = self.buffer[..newline_pos].to_string();
            self.buffer.drain(..=newline_pos);
            if line.ends_with('\r') {
                line.pop();
            }
            self.process_line(&line, &mut frames);
        }

        Ok(frames)
    }

    /// Flush any remaining buffered data at EOF.
    pub fn finish(&mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        if !self.buffer.is_empty() {
            let mut line = std::mem::take(&mut self.buffer);
            if line.ends_with('\r') {
                line.pop();
            }
            self.process_line(&line, &mut frames);
        }
        self.flush_event(&mut frames);
        frames
    }

    fn process_line(&mut self, line: &str, frames: &mut Vec<SseFrame>) {
        if line.is_empty() {
            self.flush_event(frames);
            return;
        }
        // Keep-alive / comment line
        if line.starts_with(':') {
            return;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(payload.to_string());
        }
        // Other fields (`event:`, `id:`, `retry:`) are ignored for OpenAI SSE.
    }

    fn flush_event(&mut self, frames: &mut Vec<SseFrame>) {
        if self.data_lines.is_empty() {
            return;
        }
        let joined = self.data_lines.join("\n");
        self.data_lines.clear();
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
    fn utf8_decoder_preserves_multibyte_chars_across_chunks() {
        let s = "hello — 🚀 world";
        let b = s.as_bytes();
        let mut dec = Utf8ChunkDecoder::new();
        let mut out = String::new();
        for chunk in b.chunks(2) {
            out.push_str(&dec.push(chunk));
        }
        out.push_str(&dec.finish());
        assert_eq!(out, s);
    }
}
