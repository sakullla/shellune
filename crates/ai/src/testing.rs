//! In-process loopback mock SSE HTTP server for testing `shellune-ai` and UI flows.
//!
//! Only compiled in `cfg(test)` or with `--features test-support`.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

/// One HTTP request recorded by [`MockAiServer`].
#[derive(Clone, Debug)]
pub struct RecordedRequest {
    /// HTTP method (`POST`, ...).
    pub method: String,
    /// Request target path (`/v1/chat/completions`, `/v1/messages`, ...).
    pub path: String,
    /// Lowercased HTTP headers.
    pub headers: BTreeMap<String, String>,
    /// Raw UTF-8 request body.
    pub body: String,
    /// Parsed JSON body, if valid JSON.
    pub json: Option<Value>,
}

/// One SSE chunk frame scheduled by [`MockResponse::SseStream`].
#[derive(Clone, Debug)]
pub struct SseFrame {
    /// Optional delay before writing and flushing this frame.
    pub delay: Duration,
    /// Raw SSE payload (e.g. `"data: {...}\n\n"`).
    pub raw: String,
}

impl SseFrame {
    /// An immediate SSE frame with no delay.
    #[must_use]
    pub fn immediate(raw: impl Into<String>) -> Self {
        Self {
            delay: Duration::ZERO,
            raw: raw.into(),
        }
    }

    /// An SSE frame written after `delay`.
    #[must_use]
    pub fn delayed(delay: Duration, raw: impl Into<String>) -> Self {
        Self {
            delay,
            raw: raw.into(),
        }
    }
}

/// Scripted HTTP response served by [`MockAiServer`].
#[derive(Clone, Debug)]
pub enum MockResponse {
    /// Streams `frames` over HTTP/1.1 chunked `text/event-stream`.
    SseStream {
        /// Optional delay before writing status and headers.
        header_delay: Duration,
        /// Ordered SSE frames flushed incrementally.
        frames: Vec<SseFrame>,
        /// Optional stall after the last frame before closing the stream.
        tail_delay: Duration,
    },
    /// Sends a fixed JSON response with custom status and headers.
    Json {
        /// HTTP status code.
        status: u16,
        /// Extra response headers.
        headers: Vec<(String, String)>,
        /// Raw JSON body.
        body: String,
    },
    /// Sends a fixed response with arbitrary status, optional `Content-Type`, and body.
    Raw {
        /// HTTP status code.
        status: u16,
        /// Optional `Content-Type` header value.
        content_type: Option<String>,
        /// Extra response headers.
        headers: Vec<(String, String)>,
        /// Raw response body.
        body: String,
    },
    /// Drops the TCP connection immediately without sending a response.
    DropConnection,
}

impl MockResponse {
    /// Helper building a standard OpenAI-compatible SSE stream from text chunks.
    #[must_use]
    pub fn openai_sse(model: &str, chunks: &[&str]) -> Self {
        let mut frames: Vec<SseFrame> = chunks
            .iter()
            .map(|text| {
                let payload = json!({
                    "id": "chatcmpl-mock",
                    "object": "chat.completion.chunk",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "delta": { "content": text },
                        "finish_reason": null
                    }]
                });
                SseFrame::immediate(format!("data: {payload}\n\n"))
            })
            .collect();
        let finish = json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion.chunk",
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "stop"
            }]
        });
        frames.push(SseFrame::immediate(format!("data: {finish}\n\n")));
        frames.push(SseFrame::immediate("data: [DONE]\n\n"));
        Self::SseStream {
            header_delay: Duration::ZERO,
            frames,
            tail_delay: Duration::ZERO,
        }
    }

    /// Helper building a standard OpenAI Responses SSE stream from text chunks.
    #[must_use]
    pub fn openai_responses_sse(model: &str, chunks: &[&str]) -> Self {
        let mut frames: Vec<SseFrame> = chunks
            .iter()
            .enumerate()
            .map(|(sequence_number, text)| {
                let payload = json!({
                    "type": "response.output_text.delta",
                    "item_id": "msg-mock",
                    "output_index": 0,
                    "content_index": 0,
                    "sequence_number": sequence_number,
                    "delta": text,
                });
                SseFrame::immediate(format!(
                    "event: response.output_text.delta\ndata: {payload}\n\n"
                ))
            })
            .collect();
        let output_text = chunks.concat();
        let completed = json!({
            "type": "response.completed",
            "sequence_number": chunks.len(),
            "response": {
                "id": "resp-mock",
                "status": "completed",
                "model": model,
                "output_text": output_text,
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": output_text }]
                }]
            }
        });
        frames.push(SseFrame::immediate(format!(
            "event: response.completed\ndata: {completed}\n\n"
        )));
        Self::SseStream {
            header_delay: Duration::ZERO,
            frames,
            tail_delay: Duration::ZERO,
        }
    }

    /// Helper building a standard Anthropic Messages SSE stream from text chunks.
    #[must_use]
    pub fn anthropic_sse(model: &str, chunks: &[&str]) -> Self {
        let mut frames = vec![
            SseFrame::immediate(format!(
                "event: message_start\ndata: {}\n\n",
                json!({
                    "type": "message_start",
                    "message": { "id": "msg-mock", "model": model, "role": "assistant" }
                })
            )),
            SseFrame::immediate(format!(
                "event: content_block_start\ndata: {}\n\n",
                json!({
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": { "type": "text", "text": "" }
                })
            )),
            SseFrame::immediate("event: ping\ndata: {\"type\":\"ping\"}\n\n"),
        ];
        for text in chunks {
            frames.push(SseFrame::immediate(format!(
                "event: content_block_delta\ndata: {}\n\n",
                json!({
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": text }
                })
            )));
        }
        frames.push(SseFrame::immediate(
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        ));
        frames.push(SseFrame::immediate(
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        ));
        frames.push(SseFrame::immediate(
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ));
        Self::SseStream {
            header_delay: Duration::ZERO,
            frames,
            tail_delay: Duration::ZERO,
        }
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<MockResponse>,
    recorded: Vec<RecordedRequest>,
}

/// Loopback-only mock HTTP SSE server. Dropping it stops the listener cleanly.
pub struct MockAiServer {
    address: SocketAddr,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MockAiServer {
    /// Starts a mock server bound strictly to `127.0.0.1:0`.
    ///
    /// # Panics
    ///
    /// Panics if no loopback TCP port can be bound.
    #[must_use]
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback port");
        let address = listener.local_addr().expect("local addr");
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                for incoming in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = incoming else { continue };
                    let state = Arc::clone(&state);
                    let stop = Arc::clone(&stop);
                    std::thread::spawn(move || handle_connection(stream, &state, &stop));
                }
            })
        };
        Self {
            address,
            state,
            stop,
            thread: Some(thread),
        }
    }

    /// Base URL without trailing slash, e.g. `http://127.0.0.1:<port>/v1`.
    #[must_use]
    pub fn base_url(&self, suffix: &str) -> String {
        let trimmed = suffix.trim_matches('/');
        if trimmed.is_empty() {
            format!("http://{}", self.address)
        } else {
            format!("http://{}/{trimmed}", self.address)
        }
    }

    /// Queues the next scripted response.
    pub fn enqueue(&self, response: MockResponse) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.queue.push_back(response);
    }

    /// Returns a snapshot of all requests received so far.
    #[must_use]
    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.recorded.clone()
    }
}

impl Drop for MockAiServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.address);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(stream: TcpStream, state: &Arc<Mutex<State>>, stop: &Arc<AtomicBool>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();

    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body_bytes = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body_bytes).is_err() {
        return;
    }
    let body = String::from_utf8_lossy(&body_bytes).into_owned();
    let json = serde_json::from_slice::<Value>(&body_bytes).ok();

    let response = {
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.recorded.push(RecordedRequest {
            method,
            path,
            headers,
            body,
            json,
        });
        guard.queue.pop_front()
    };

    let Some(response) = response else {
        let _ = write!(
            writer,
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: 39\r\nConnection: close\r\n\r\n{{\"error\":{{\"message\":\"no mock queued\"}}}}"
        );
        return;
    };

    match response {
        MockResponse::DropConnection => {}
        MockResponse::Json {
            status,
            headers,
            body,
        } => {
            let reason = status_reason(status);
            let mut head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (name, value) in headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            let _ = writer.write_all(head.as_bytes());
            let _ = writer.write_all(body.as_bytes());
            let _ = writer.flush();
        }
        MockResponse::Raw {
            status,
            content_type,
            headers,
            body,
        } => {
            let reason = status_reason(status);
            let mut head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            if let Some(ct) = content_type {
                head.push_str(&format!("Content-Type: {ct}\r\n"));
            }
            for (name, value) in headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            let _ = writer.write_all(head.as_bytes());
            if !body.is_empty() {
                let _ = writer.write_all(body.as_bytes());
            }
            let _ = writer.flush();
        }
        MockResponse::SseStream {
            header_delay,
            frames,
            tail_delay,
        } => {
            if !sleep_unless_stopped(header_delay, stop) {
                return;
            }
            let head = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream; charset=utf-8\r\n",
                "Cache-Control: no-cache\r\n",
                "Transfer-Encoding: chunked\r\n",
                "Connection: close\r\n",
                "\r\n"
            );
            if writer.write_all(head.as_bytes()).is_err() || writer.flush().is_err() {
                return;
            }
            for frame in frames {
                if !sleep_unless_stopped(frame.delay, stop) {
                    return;
                }
                let raw = frame.raw.as_bytes();
                if raw.is_empty() {
                    continue;
                }
                if write!(writer, "{:x}\r\n", raw.len()).is_err()
                    || writer.write_all(raw).is_err()
                    || writer.write_all(b"\r\n").is_err()
                    || writer.flush().is_err()
                {
                    return;
                }
            }
            if !sleep_unless_stopped(tail_delay, stop) {
                return;
            }
            let _ = writer.write_all(b"0\r\n\r\n");
            let _ = writer.flush();
        }
    }
}

fn sleep_unless_stopped(duration: Duration, stop: &AtomicBool) -> bool {
    if duration.is_zero() {
        return !stop.load(Ordering::SeqCst);
    }
    let step = Duration::from_millis(20);
    let mut remaining = duration;
    while !remaining.is_zero() {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let nap = remaining.min(step);
        std::thread::sleep(nap);
        remaining = remaining.saturating_sub(nap);
    }
    !stop.load(Ordering::SeqCst)
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        529 => "Overloaded",
        _ => "Status",
    }
}
