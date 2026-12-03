//! Incremental Server-Sent Events (SSE) parser with real-time cancellation checks.

use std::io::{self, BufRead};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::AiError;

/// Hard upper bound on a single SSE line (1 MiB) to guard against malformed streams.
const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;

/// One parsed SSE event frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SseEvent {
    /// Optional `event:` field.
    pub(crate) event: Option<String>,
    /// Joined `data:` lines (separated by `\n`).
    pub(crate) data: String,
}

/// Incremental SSE stream reader over any [`BufRead`].
pub(crate) struct SseReader<R> {
    reader: R,
    line_buf: Vec<u8>,
}

impl<R: BufRead> SseReader<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self {
            reader,
            line_buf: Vec::with_capacity(512),
        }
    }

    /// Reads the next complete SSE event, returning `Ok(None)` at clean EOF or
    /// `Err(AiError::Cancelled)` if `cancel` is set.
    pub(crate) fn next_event(&mut self, cancel: &AtomicBool) -> Result<Option<SseEvent>, AiError> {
        let mut event_type: Option<String> = None;
        let mut data = String::new();
        let mut has_data = false;

        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(AiError::Cancelled);
            }

            self.line_buf.clear();
            let bytes_read = match read_bounded_line(&mut self.reader, &mut self.line_buf) {
                Ok(n) => n,
                Err(error) => {
                    if cancel.load(Ordering::Acquire) {
                        return Err(AiError::Cancelled);
                    }
                    return Err(classify_io_error(&error));
                }
            };

            if cancel.load(Ordering::Acquire) {
                return Err(AiError::Cancelled);
            }

            if bytes_read == 0 {
                if has_data {
                    return Ok(Some(SseEvent {
                        event: event_type,
                        data,
                    }));
                }
                return Ok(None);
            }

            // Strip trailing LF and optional CR.
            if self.line_buf.last() == Some(&b'\n') {
                self.line_buf.pop();
            }
            if self.line_buf.last() == Some(&b'\r') {
                self.line_buf.pop();
            }

            let line =
                std::str::from_utf8(&self.line_buf).map_err(|_| AiError::InvalidResponse {
                    reason: "SSE stream contained invalid UTF-8".to_owned(),
                })?;

            // Blank line dispatches the accumulated event.
            if line.is_empty() {
                if has_data {
                    return Ok(Some(SseEvent {
                        event: event_type,
                        data,
                    }));
                }
                event_type = None;
                continue;
            }

            // Comment / heartbeat line.
            if line.starts_with(':') {
                continue;
            }

            let (field, value) = match line.split_once(':') {
                Some((field, rest)) => (field, rest.strip_prefix(' ').unwrap_or(rest)),
                None => (line, ""),
            };

            match field {
                "event" => {
                    event_type = Some(value.to_owned());
                }
                "data" => {
                    if has_data {
                        data.push('\n');
                    }
                    data.push_str(value);
                    has_data = true;
                }
                _ => {}
            }
        }
    }
}

fn read_bounded_line<R: BufRead>(reader: &mut R, out: &mut Vec<u8>) -> io::Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let take = newline_pos.map_or(available.len(), |idx| idx + 1);
        if total + take > MAX_SSE_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SSE line exceeded maximum allowed size",
            ));
        }
        out.extend_from_slice(&available[..take]);
        reader.consume(take);
        total += take;
        if newline_pos.is_some() {
            return Ok(total);
        }
    }
}

fn classify_io_error(error: &io::Error) -> AiError {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => AiError::Timeout,
        io::ErrorKind::InvalidData => AiError::InvalidResponse {
            reason: error.to_string(),
        },
        _ => AiError::Network {
            reason: error.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_crlf_comments_multiline_data_and_event_types() {
        let raw = concat!(
            ": keep-alive\r\n",
            "\r\n",
            "event: content_block_delta\r\n",
            "data: {\"a\": 1}\r\n",
            "\r\n",
            "data: line 1\n",
            "data: line 2\n",
            "\n",
            "data: [DONE]",
        );
        let cancel = AtomicBool::new(false);
        let mut reader = SseReader::new(Cursor::new(raw.as_bytes()));

        let first = reader.next_event(&cancel).expect("first").expect("some");
        assert_eq!(first.event.as_deref(), Some("content_block_delta"));
        assert_eq!(first.data, "{\"a\": 1}");

        let second = reader.next_event(&cancel).expect("second").expect("some");
        assert_eq!(second.event, None);
        assert_eq!(second.data, "line 1\nline 2");

        let third = reader.next_event(&cancel).expect("third").expect("some");
        assert_eq!(third.data, "[DONE]");

        assert_eq!(reader.next_event(&cancel).expect("eof"), None);
    }

    #[test]
    fn stops_immediately_when_cancelled() {
        let raw = "data: chunk1\n\ndata: chunk2\n\n";
        let cancel = AtomicBool::new(true);
        let mut reader = SseReader::new(Cursor::new(raw.as_bytes()));
        assert_eq!(reader.next_event(&cancel), Err(AiError::Cancelled));
    }
}
