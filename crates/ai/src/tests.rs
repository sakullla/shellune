use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use shellune_core::{
    AiProtocol, AiProviderConfig, ConnectionRecord, HostConfig, NoteBook, NoteScope, RdpConfig,
    SecretString, SerialConfig, VncConfig,
};

use crate::testing::{MockAiServer, MockResponse, SseFrame};
use crate::{
    ANTHROPIC_API_VERSION, AiClient, AiError, AiReasoningEffort, AiTimeouts, AiTokenUsage,
    AiToolCall, AiToolSpec, ChatMessage, ChatRequest, CommandBlockContext, ContextChip,
    ExplicitContext, FinishReason, HostMetadataContext, NoteContext, StreamEvent,
    resolve_endpoint_url,
};

fn openai_provider(base_url: String) -> AiProviderConfig {
    AiProviderConfig::new(
        "Mock OpenAI",
        AiProtocol::OpenAiCompatible,
        base_url,
        "gpt-4.1-mini",
        false,
        true,
    )
    .expect("valid loopback provider")
}

fn anthropic_provider(base_url: String) -> AiProviderConfig {
    AiProviderConfig::new(
        "Mock Anthropic",
        AiProtocol::Anthropic,
        base_url,
        "claude-sonnet-4-20250514",
        false,
        true,
    )
    .expect("valid loopback provider")
}

fn responses_provider(base_url: String) -> AiProviderConfig {
    AiProviderConfig::new(
        "Mock OpenAI Responses",
        AiProtocol::OpenAiResponses,
        base_url,
        "gpt-4.1-mini",
        false,
        true,
    )
    .expect("valid loopback provider")
}

#[test]
fn openai_compatible_streams_deltas_utf8_headers_and_history() {
    let server = MockAiServer::start();
    server.enqueue(MockResponse::openai_sse(
        "gpt-4.1-mini",
        &["请运行 ", "`ss -tlnp`", " 查看监听端口。"],
    ));

    let client = AiClient::new();
    let provider = openai_provider(server.base_url("v1"));
    let api_key = SecretString::new("sk-openai-live-secret-999");
    let request = ChatRequest::new("Check listening ports")
        .with_history(vec![
            ChatMessage::user("Earlier question"),
            ChatMessage::assistant("Earlier answer"),
        ])
        .with_max_tokens(512)
        .with_temperature(0.2);

    let mut events = Vec::new();
    let response = client
        .stream_chat(
            &provider,
            Some(&api_key),
            &request,
            Arc::new(AtomicBool::new(false)),
            |event| events.push(event),
        )
        .expect("stream succeeds");

    assert_eq!(response.content, "请运行 `ss -tlnp` 查看监听端口。");
    assert_eq!(response.finish_reason, Some(FinishReason::Stop));
    assert_eq!(response.model.as_deref(), Some("gpt-4.1-mini"));
    assert_eq!(
        events,
        vec![
            StreamEvent::TextDelta("请运行 ".to_owned()),
            StreamEvent::TextDelta("`ss -tlnp`".to_owned()),
            StreamEvent::TextDelta(" 查看监听端口。".to_owned()),
            StreamEvent::Done {
                finish_reason: Some(FinishReason::Stop),
            },
        ]
    );

    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 1);
    let req = &recorded[0];
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/v1/chat/completions");
    assert_eq!(
        req.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-openai-live-secret-999")
    );
    let payload = req.json.as_ref().expect("valid json body");
    assert_eq!(payload["model"], "gpt-4.1-mini");
    assert_eq!(payload["stream"], true);
    assert_eq!(payload["max_tokens"], 512);
    // R9: no external MCP client or tool definitions are ever sent.
    assert!(payload.get("tools").is_none());
    assert!(payload.get("mcp_servers").is_none());
    let messages = payload["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[1]["content"], "Earlier question");
    assert_eq!(messages[2]["role"], "assistant");
    assert_eq!(messages[2]["content"], "Earlier answer");
    assert_eq!(messages[3]["role"], "user");
    assert_eq!(messages[3]["content"], "Check listening ports");
}

#[test]
fn anthropic_streams_sse_deltas_ignores_non_text_deltas_and_sets_headers() {
    let server = MockAiServer::start();
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(format!(
                "event: message_start\ndata: {}\n\n",
                json!({
                    "type": "message_start",
                    "message": { "id": "msg-1", "model": "claude-sonnet-4-20250514" }
                })
            )),
            SseFrame::immediate(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"internal\"}}\n\n",
            ),
            SseFrame::immediate(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Check \"}}\n\n",
            ),
            SseFrame::immediate("event: ping\ndata: {\"type\":\"ping\"}\n\n"),
            SseFrame::immediate(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"nginx error.log.\"}}\n\n",
            ),
            SseFrame::immediate(
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
            ),
            SseFrame::immediate("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });

    let client = AiClient::new();
    let provider = anthropic_provider(server.base_url(""));
    let api_key = SecretString::new("sk-ant-api03-secret-abc");
    let request = ChatRequest::new("Why 502?").with_system_prompt("Be terse.");

    let mut deltas = Vec::new();
    let response = client
        .stream_chat(
            &provider,
            Some(&api_key),
            &request,
            Arc::new(AtomicBool::new(false)),
            |event| {
                if let StreamEvent::TextDelta(chunk) = event {
                    deltas.push(chunk);
                }
            },
        )
        .expect("anthropic stream succeeds");

    assert_eq!(deltas, vec!["Check ", "nginx error.log."]);
    assert_eq!(response.content, "Check nginx error.log.");
    assert_eq!(response.finish_reason, Some(FinishReason::Stop));
    assert_eq!(response.model.as_deref(), Some("claude-sonnet-4-20250514"));

    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 1);
    let req = &recorded[0];
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/v1/messages");
    assert_eq!(
        req.headers.get("x-api-key").map(String::as_str),
        Some("sk-ant-api03-secret-abc")
    );
    assert_eq!(
        req.headers.get("anthropic-version").map(String::as_str),
        Some(ANTHROPIC_API_VERSION)
    );
    assert!(!req.headers.contains_key("authorization"));

    let payload = req.json.as_ref().expect("json");
    assert_eq!(payload["model"], "claude-sonnet-4-20250514");
    assert_eq!(payload["system"], "Be terse.");
    assert_eq!(payload["stream"], true);
    assert_eq!(payload["max_tokens"], 4096);
    assert!(payload.get("tools").is_none());
    let messages = payload["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "Why 502?");
}

#[test]
fn local_loopback_provider_works_without_api_key_or_insecure_flag() {
    let server = MockAiServer::start();
    server.enqueue(MockResponse::openai_sse("qwen2.5-coder", &["ok"]));

    let provider = AiProviderConfig::new(
        "Local Ollama",
        AiProtocol::OpenAiCompatible,
        server.base_url("v1"),
        "qwen2.5-coder",
        false,
        false,
    )
    .expect("loopback http allowed");

    let response = AiClient::new()
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("hello"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("succeeds without api key");

    assert_eq!(response.content, "ok");
    let req = &server.recorded_requests()[0];
    assert!(!req.headers.contains_key("authorization"));
}

#[test]
fn empty_request_is_rejected_without_network_io() {
    let server = MockAiServer::start();
    let provider = openai_provider(server.base_url("v1"));
    let err = AiClient::new()
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("   "),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("empty request rejected");
    assert_eq!(err, AiError::EmptyRequest);
    assert!(server.recorded_requests().is_empty());
}

#[test]
fn cancellation_before_request_mid_stream_and_while_waiting_for_headers() {
    let server = MockAiServer::start();
    let provider = openai_provider(server.base_url("v1"));
    let client = AiClient::new();

    // 1. Pre-cancelled flag sends zero HTTP requests.
    let pre_cancel = Arc::new(AtomicBool::new(true));
    let err = client
        .stream_chat(&provider, None, &ChatRequest::new("hi"), pre_cancel, |_| {})
        .expect_err("cancelled before start");
    assert_eq!(err, AiError::Cancelled);
    assert!(err.is_cancelled());
    assert!(server.recorded_requests().is_empty());

    // 2. Mid-stream cancellation aborts a stalled stream promptly while keeping received deltas.
    let first_chunk = format!(
        "data: {}\n\n",
        json!({
            "model": "gpt-4.1-mini",
            "choices": [{ "index": 0, "delta": { "content": "partial-1 " }, "finish_reason": null }]
        })
    );
    let stalled_chunk = format!(
        "data: {}\n\n",
        json!({
            "model": "gpt-4.1-mini",
            "choices": [{ "index": 0, "delta": { "content": "never-arrives" }, "finish_reason": null }]
        })
    );
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(first_chunk),
            SseFrame::delayed(Duration::from_secs(10), stalled_chunk),
        ],
        tail_delay: Duration::ZERO,
    });

    let cancel_mid = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel_mid);
    let mut received = Vec::new();
    let started = Instant::now();
    let err = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("stream slowly"),
            cancel_mid,
            |event| {
                if let StreamEvent::TextDelta(text) = event {
                    received.push(text);
                    let flag = Arc::clone(&cancel_trigger);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(20));
                        flag.store(true, Ordering::SeqCst);
                    });
                }
            },
        )
        .expect_err("cancelled mid-stream");
    assert_eq!(err, AiError::Cancelled);
    assert_eq!(received, vec!["partial-1 "]);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "mid-stream cancel took too long: {:?}",
        started.elapsed()
    );

    // 3. Cancellation while awaiting response headers aborts promptly.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::from_secs(10),
        frames: vec![SseFrame::immediate("data: [DONE]\n\n")],
        tail_delay: Duration::ZERO,
    });
    let cancel_headers = Arc::new(AtomicBool::new(false));
    let cancel_headers_bg = Arc::clone(&cancel_headers);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        cancel_headers_bg.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let err = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("stalled headers"),
            cancel_headers,
            |_| {},
        )
        .expect_err("cancelled awaiting headers");
    stopper.join().expect("join");
    assert_eq!(err, AiError::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "header cancel took too long: {:?}",
        started.elapsed()
    );
}

#[test]
fn auth_rate_limit_provider_redirect_network_timeout_errors_never_leak_api_key() {
    let server = MockAiServer::start();
    let provider = openai_provider(server.base_url("v1"));
    let secret_raw = "sk-super-secret-value-do-not-leak-777";
    let api_key = SecretString::new(secret_raw);
    let client = AiClient::new();

    // 401 with echoed API key in response body -> scrubbed.
    server.enqueue(MockResponse::Json {
        status: 401,
        headers: Vec::new(),
        body: json!({
            "error": {
                "message": format!("Incorrect API key provided: {secret_raw}")
            }
        })
        .to_string(),
    });
    let err = client
        .stream_chat(
            &provider,
            Some(&api_key),
            &ChatRequest::new("test"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("401");
    assert!(
        matches!(err, AiError::Authentication { status: 401, .. }),
        "{err:?}"
    );
    let rendered = format!("{err} | {err:?}");
    assert!(!rendered.contains(secret_raw), "API key leaked: {rendered}");
    assert!(rendered.contains("[REDACTED]"), "{rendered}");

    // 429 with Retry-After header.
    server.enqueue(MockResponse::Json {
        status: 429,
        headers: vec![("Retry-After".to_owned(), "42".to_owned())],
        body: json!({ "error": { "message": "Rate limit exceeded" } }).to_string(),
    });
    let err = client
        .stream_chat(
            &provider,
            Some(&api_key),
            &ChatRequest::new("test"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("429");
    assert_eq!(
        err,
        AiError::RateLimited {
            status: 429,
            retry_after_secs: Some(42),
            message: "Rate limit exceeded".to_owned(),
        }
    );

    // 302 redirect is NOT followed (prevents leaking credentials or downgrading HTTPS).
    server.enqueue(MockResponse::Json {
        status: 302,
        headers: vec![(
            "Location".to_owned(),
            "http://10.0.0.99/steal-credentials".to_owned(),
        )],
        body: json!({ "message": "Moved" }).to_string(),
    });
    let err = client
        .stream_chat(
            &provider,
            Some(&api_key),
            &ChatRequest::new("test"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("302 not followed");
    assert_eq!(
        err,
        AiError::Provider {
            status: 302,
            message: "Moved".to_owned(),
        }
    );

    // 500 server error.
    server.enqueue(MockResponse::Json {
        status: 500,
        headers: Vec::new(),
        body: json!({ "error": { "message": "Upstream crashed" } }).to_string(),
    });
    let err = client
        .stream_chat(
            &provider,
            Some(&api_key),
            &ChatRequest::new("test"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("500");
    assert_eq!(
        err,
        AiError::Provider {
            status: 500,
            message: "Upstream crashed".to_owned(),
        }
    );

    // Anthropic in-stream error event echoing key -> scrubbed.
    let anthropic = anthropic_provider(server.base_url(""));
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![SseFrame::immediate(format!(
            "event: error\ndata: {}\n\n",
            json!({
                "type": "error",
                "error": {
                    "type": "authentication_error",
                    "message": format!("Invalid x-api-key {secret_raw}")
                }
            })
        ))],
        tail_delay: Duration::ZERO,
    });
    let err = client
        .stream_chat(
            &anthropic,
            Some(&api_key),
            &ChatRequest::new("test"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("inline auth error");
    assert!(
        matches!(err, AiError::Authentication { status: 401, .. }),
        "{err:?}"
    );
    assert!(!err.to_string().contains(secret_raw), "{err}");

    // Dropped connection -> Network error.
    server.enqueue(MockResponse::DropConnection);
    let err = client
        .stream_chat(
            &provider,
            Some(&api_key),
            &ChatRequest::new("test"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("dropped");
    assert!(matches!(err, AiError::Network { .. }), "{err:?}");
    assert!(!err.to_string().contains(secret_raw), "{err}");

    // Malformed SSE JSON -> InvalidResponse.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![SseFrame::immediate("data: {not-valid-json\n\n")],
        tail_delay: Duration::ZERO,
    });
    let err = client
        .stream_chat(
            &provider,
            Some(&api_key),
            &ChatRequest::new("test"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("malformed json");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");

    // Timeout with short client timeout.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::from_millis(400),
        frames: vec![SseFrame::immediate("data: [DONE]\n\n")],
        tail_delay: Duration::ZERO,
    });
    let fast_client = AiClient::with_timeouts(AiTimeouts {
        connect: Duration::from_secs(2),
        response_headers: Duration::from_millis(80),
        idle_read: Duration::from_millis(80),
    });
    let err = fast_client
        .stream_chat(
            &provider,
            Some(&api_key),
            &ChatRequest::new("slow"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("timeout");
    assert_eq!(err, AiError::Timeout);

    // Unreachable closed loopback port -> Network error.
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("ephemeral");
        listener.local_addr().expect("addr").port()
    };
    let unreachable = openai_provider(format!("http://127.0.0.1:{closed_port}/v1"));
    let err = client
        .stream_chat(
            &unreachable,
            Some(&api_key),
            &ChatRequest::new("unreachable"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("unreachable");
    assert!(matches!(err, AiError::Network { .. }), "{err:?}");
    assert!(!err.to_string().contains(secret_raw), "{err}");
}

#[test]
fn non_loopback_http_guard_rejects_unconfirmed_and_allows_confirmed_or_loopback() {
    let raw_unconfirmed = r#"{
        "id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
        "name": "LAN Proxy",
        "protocol": "openai_compatible",
        "base_url": "http://10.0.0.15:8080/v1",
        "model": "llama3",
        "allow_insecure_http": false
    }"#;
    let unconfirmed: AiProviderConfig = serde_json::from_str(raw_unconfirmed).expect("decodes");
    let client = AiClient::new();
    let err = client
        .stream_chat(
            &unconfirmed,
            None,
            &ChatRequest::new("ping"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("must refuse unconfirmed non-loopback http");
    assert_eq!(
        err,
        AiError::InsecureHttpNotConfirmed {
            host: "10.0.0.15".to_owned(),
        }
    );

    let confirmed = AiProviderConfig::new(
        "LAN Proxy Confirmed",
        AiProtocol::OpenAiCompatible,
        "http://10.0.0.15:8080/v1",
        "llama3",
        true,
        false,
    )
    .expect("confirmed allowed");
    assert_eq!(
        resolve_endpoint_url(&confirmed).expect("url"),
        "http://10.0.0.15:8080/v1/chat/completions"
    );
    assert!(AiClient::build_payload(&confirmed, &ChatRequest::new("ping")).is_ok());

    let loopback_v6 = AiProviderConfig::new(
        "Loopback v6",
        AiProtocol::Anthropic,
        "http://[::1]:8080",
        "claude-sonnet-4-20250514",
        false,
        false,
    )
    .expect("loopback ipv6 allowed without insecure flag");
    assert_eq!(
        resolve_endpoint_url(&loopback_v6).expect("url"),
        "http://[::1]:8080/v1/messages"
    );
}

#[test]
fn explicit_context_payload_sends_zero_scrollback_when_empty_and_only_attached_chips_when_present()
{
    let server = MockAiServer::start();
    let provider = openai_provider(server.base_url("v1"));
    let client = AiClient::new();

    // 1. Empty ExplicitContext: wire payload contains ONLY the user prompt.
    server.enqueue(MockResponse::openai_sse("gpt-4.1-mini", &["clean"]));
    client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Explain systemd restart policies"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("empty context request");

    let first_payload = server.recorded_requests()[0].json.clone().expect("json");
    let first_user_content = first_payload["messages"][1]["content"]
        .as_str()
        .expect("user message string");
    assert_eq!(first_user_content, "Explain systemd restart policies");
    for forbidden in [
        "Selected Terminal Text",
        "Command Block",
        "Host Metadata",
        "Runbook Note",
        "password",
        "private_key",
        "passphrase",
        "scrollback",
    ] {
        assert!(
            !first_user_content.contains(forbidden),
            "unexpected {forbidden} in empty-context user payload: {first_user_content}"
        );
    }
    let payload_obj = first_payload.as_object().expect("top-level json object");
    for forbidden_key in [
        "password",
        "private_key",
        "passphrase",
        "token",
        "api_key",
        "secret",
        "terminal_output",
        "scrollback",
        "tools",
        "mcp_servers",
    ] {
        assert!(
            !payload_obj.contains_key(forbidden_key),
            "unexpected key {forbidden_key} in payload: {first_payload}"
        );
    }

    // 2. Explicit chips attached: wire payload includes ONLY attached chips & desensitized host metadata.
    let mut host = HostConfig::new("db-primary", "10.50.0.10", 2222, "dba-root").expect("host");
    host.set_identity_file(Some("/home/ops/.ssh/id_dba_secret"));
    host.set_group(Some("Prod/Database"));

    let mut notes = NoteBook::new();
    let note_id = notes
        .create(
            "Postgres Failover",
            vec!["pg".to_owned()],
            NoteScope::Global,
            "Run `pg_ctl status` before promoting.",
            1_700_000_001,
        )
        .expect("note");

    let context = ExplicitContext::new()
        .with_chip(ContextChip::SelectedTerminalText {
            label: Some("db-primary".to_owned()),
            text: "FATAL: remaining connection slots are reserved".to_owned(),
            unredacted: false,
        })
        .with_chip(ContextChip::CommandBlock(CommandBlockContext {
            command: "systemctl status postgresql".to_owned(),
            output: "Active: active (running)".to_owned(),
            exit_code: Some(0),
            cwd: Some("/var/log/postgresql".to_owned()),
            unredacted: false,
        }))
        .with_chip(ContextChip::HostMetadata(
            HostMetadataContext::from_connection(&ConnectionRecord::Ssh(host)),
        ))
        .with_chip(ContextChip::Note(NoteContext::from_note(
            notes.get(note_id).expect("note"),
        )));

    server.enqueue(MockResponse::openai_sse("gpt-4.1-mini", &["diagnosed"]));
    client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("What is wrong?").with_context(context),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("context request");

    let second_payload = server.recorded_requests()[1].json.clone().expect("json");
    let second_user_content = second_payload["messages"][1]["content"]
        .as_str()
        .expect("user content");
    assert!(second_user_content.contains("FATAL: remaining connection slots are reserved"));
    assert!(second_user_content.contains("systemctl status postgresql"));
    assert!(second_user_content.contains("db-primary"));
    assert!(second_user_content.contains("10.50.0.10"));
    assert!(second_user_content.contains("2222"));
    assert!(second_user_content.contains("Prod/Database"));
    assert!(second_user_content.contains("Postgres Failover"));
    assert!(second_user_content.contains("pg_ctl status"));
    assert!(second_user_content.contains("What is wrong?"));
    // Sensitive host fields must never appear.
    assert!(!second_user_content.contains("dba-root"));
    assert!(!second_user_content.contains("id_dba_secret"));
}

#[test]
fn request_body_redacts_terminal_chip_secrets_unless_lifted_or_disabled() {
    const KEY: &str = "sk-live-ZyXwVu9876543210AbCdEfGh";
    let server = MockAiServer::start();
    let provider = openai_provider(server.base_url("v1"));
    let client = AiClient::new();
    let chip = |unredacted| ContextChip::SelectedTerminalText {
        label: None,
        text: format!("OPENAI_API_KEY={KEY}"),
        unredacted,
    };
    let cases = [
        // (request, secret expected in body)
        (
            ChatRequest::new("why").with_context(ExplicitContext::new().with_chip(chip(false))),
            false,
        ),
        (
            ChatRequest::new("why").with_context(ExplicitContext::new().with_chip(chip(true))),
            true,
        ),
        (
            ChatRequest::new("why")
                .with_context(ExplicitContext::new().with_chip(chip(false)))
                .with_redact_context(false),
            true,
        ),
    ];
    for (idx, (request, expect_secret)) in cases.iter().enumerate() {
        server.enqueue(MockResponse::openai_sse("gpt-4.1-mini", &["ok"]));
        client
            .stream_chat(
                &provider,
                None,
                request,
                Arc::new(AtomicBool::new(false)),
                |_| {},
            )
            .expect("request");
        let body = server.recorded_requests()[idx]
            .json
            .clone()
            .expect("json")
            .to_string();
        assert_eq!(body.contains(KEY), *expect_secret, "case {idx}: {body}");
        assert_eq!(
            body.contains(shellune_core::redact::REDACTED_PLACEHOLDER),
            !*expect_secret,
            "case {idx}: {body}"
        );
    }
}

#[test]
fn host_metadata_covers_rdp_vnc_and_serial_connections_without_secrets() {
    let rdp = RdpConfig::new("win-jump", "10.0.1.5", Some("Administrator")).expect("rdp");
    let rdp_meta = HostMetadataContext::from_connection(&ConnectionRecord::Rdp(rdp));
    assert_eq!(rdp_meta.protocol, "rdp");
    assert_eq!(rdp_meta.address.as_deref(), Some("10.0.1.5"));
    assert_eq!(rdp_meta.port, Some(3389));
    assert!(
        !ContextChip::HostMetadata(rdp_meta)
            .render_block()
            .contains("Administrator")
    );

    let vnc = VncConfig::new("kiosk", "10.0.1.6").expect("vnc");
    let vnc_meta = HostMetadataContext::from_connection(&ConnectionRecord::Vnc(vnc));
    assert_eq!(vnc_meta.protocol, "vnc");
    assert_eq!(vnc_meta.port, Some(5900));

    let serial = SerialConfig::new("switch-console", "/dev/ttyUSB0").expect("serial");
    let serial_meta = HostMetadataContext::from_connection(&ConnectionRecord::Serial(serial));
    assert_eq!(serial_meta.protocol, "serial");
    assert_eq!(serial_meta.address.as_deref(), Some("/dev/ttyUSB0"));
    assert_eq!(serial_meta.port, None);
}

#[test]
fn non_streaming_json_fallback_works_for_both_protocols() {
    let server = MockAiServer::start();
    let client = AiClient::new();

    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "model": "local-openai",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "Fallback OpenAI reply" },
                "finish_reason": "stop"
            }]
        })
        .to_string(),
    });
    let openai_res = client
        .stream_chat(
            &openai_provider(server.base_url("v1")),
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("openai fallback");
    assert_eq!(openai_res.content, "Fallback OpenAI reply");
    assert_eq!(openai_res.finish_reason, Some(FinishReason::Stop));

    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "model": "claude-fallback",
            "content": [{ "type": "text", "text": "Fallback Anthropic reply" }],
            "stop_reason": "end_turn"
        })
        .to_string(),
    });
    let anthropic_res = client
        .stream_chat(
            &anthropic_provider(server.base_url("")),
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("anthropic fallback");
    assert_eq!(anthropic_res.content, "Fallback Anthropic reply");
    assert_eq!(anthropic_res.finish_reason, Some(FinishReason::Stop));
}

#[test]
fn unexpected_2xx_responses_protocol_mismatches_and_malformed_json_return_invalid_response() {
    let server = MockAiServer::start();
    let client = AiClient::new();
    let openai = openai_provider(server.base_url("v1"));
    let anthropic = anthropic_provider(server.base_url(""));

    // 1. HTML 200 (e.g. corporate proxy / SSO login page) -> InvalidResponse.
    server.enqueue(MockResponse::Raw {
        status: 200,
        content_type: Some("text/html; charset=utf-8".to_owned()),
        headers: Vec::new(),
        body: "<html><body>Sign in required</body></html>".to_owned(),
    });
    let err = client
        .stream_chat(
            &openai,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("HTML 200 must fail");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");

    // 2. Plaintext 200 -> InvalidResponse.
    server.enqueue(MockResponse::Raw {
        status: 200,
        content_type: Some("text/plain".to_owned()),
        headers: Vec::new(),
        body: "OK".to_owned(),
    });
    let err = client
        .stream_chat(
            &openai,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("text/plain 200 must fail");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");

    // 3. Empty 200 without Content-Type and 204 No Content -> InvalidResponse.
    server.enqueue(MockResponse::Raw {
        status: 200,
        content_type: None,
        headers: Vec::new(),
        body: String::new(),
    });
    let err = client
        .stream_chat(
            &openai,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("empty 200 must fail");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");

    server.enqueue(MockResponse::Raw {
        status: 204,
        content_type: None,
        headers: Vec::new(),
        body: String::new(),
    });
    let err = client
        .stream_chat(
            &anthropic,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("empty 204 must fail");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");

    // 4. Empty SSE stream (only ping/comments, zero completion events) -> InvalidResponse.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(": keep-alive\n\n"),
            SseFrame::immediate("event: ping\ndata: {\"type\":\"ping\"}\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });
    let err = client
        .stream_chat(
            &anthropic,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("ping-only SSE must fail");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");

    // 5. SSE protocol mismatch: OpenAiCompatible reading Anthropic SSE frames -> InvalidResponse.
    server.enqueue(MockResponse::anthropic_sse(
        "claude-sonnet-4-20250514",
        &["wrong protocol"],
    ));
    let err = client
        .stream_chat(
            &openai,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("OpenAI reading Anthropic SSE must fail");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");

    // 6. SSE protocol mismatch: Anthropic reading OpenAI SSE frames (even without [DONE]) -> InvalidResponse.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![SseFrame::immediate(format!(
            "data: {}\n\n",
            json!({
                "model": "gpt-4.1",
                "choices": [{ "index": 0, "delta": { "content": "wrong" }, "finish_reason": "stop" }]
            })
        ))],
        tail_delay: Duration::ZERO,
    });
    let err = client
        .stream_chat(
            &anthropic,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("Anthropic reading OpenAI SSE must fail");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");

    // 7. Malformed Anthropic non-streaming 200 JSON lacking a "content" array -> InvalidResponse.
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "model": "gpt-4.1",
            "choices": [{ "message": { "role": "assistant", "content": "wrong shape" } }]
        })
        .to_string(),
    });
    let err = client
        .stream_chat(
            &anthropic,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect_err("Anthropic JSON without content array must fail");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");
}

#[test]
fn openai_compatible_explicit_null_error_field_does_not_fail_valid_responses() {
    let server = MockAiServer::start();
    let client = AiClient::new();
    let openai = openai_provider(server.base_url("v1"));

    // 1. SSE chunk with `"error": null`.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "model": "gateway-model",
                    "error": null,
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "gateway ok" },
                        "finish_reason": "stop"
                    }]
                })
            )),
            SseFrame::immediate("data: [DONE]\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });
    let sse_res = client
        .stream_chat(
            &openai,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("SSE with error: null succeeds");
    assert_eq!(sse_res.content, "gateway ok");
    assert_eq!(sse_res.finish_reason, Some(FinishReason::Stop));

    // 2. Non-streaming JSON with `"error": null`.
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "model": "gateway-model",
            "error": null,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "json ok" },
                "finish_reason": "stop"
            }]
        })
        .to_string(),
    });
    let json_res = client
        .stream_chat(
            &openai,
            None,
            &ChatRequest::new("hi"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("JSON with error: null succeeds");
    assert_eq!(json_res.content, "json ok");
    assert_eq!(json_res.finish_reason, Some(FinishReason::Stop));
}

#[test]
fn openai_responses_builds_input_instructions_and_bearer_request() {
    let server = MockAiServer::start();
    server.enqueue(MockResponse::openai_responses_sse(
        "gpt-4.1-mini",
        &["Use ", "the attached line."],
    ));
    let provider = responses_provider(server.base_url("v1"));
    let key = SecretString::new("sk-responses-secret-314");
    let context = ExplicitContext::new().with_chip(ContextChip::SelectedTerminalText {
        label: Some("selected".to_owned()),
        text: "explicit terminal line".to_owned(),
        unredacted: false,
    });
    let request = ChatRequest::new("Diagnose this")
        .with_system_prompt("Be exact.")
        .with_history(vec![
            ChatMessage::user("Earlier question"),
            ChatMessage::assistant("Earlier answer"),
        ])
        .with_context(context)
        .with_max_tokens(321)
        .with_temperature(0.25);

    let mut events = Vec::new();
    let response = AiClient::new()
        .stream_chat(
            &provider,
            Some(&key),
            &request,
            Arc::new(AtomicBool::new(false)),
            |event| events.push(event),
        )
        .expect("Responses stream succeeds");

    assert_eq!(response.content, "Use the attached line.");
    assert_eq!(response.model.as_deref(), Some("gpt-4.1-mini"));
    assert_eq!(response.finish_reason, Some(FinishReason::Stop));
    assert_eq!(
        events,
        vec![
            StreamEvent::TextDelta("Use ".to_owned()),
            StreamEvent::TextDelta("the attached line.".to_owned()),
            StreamEvent::Done {
                finish_reason: Some(FinishReason::Stop),
            },
        ],
        "completed output_text must not be appended after deltas"
    );

    let recorded = server.recorded_requests();
    let req = &recorded[0];
    assert_eq!(req.path, "/v1/responses");
    assert_eq!(
        req.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-responses-secret-314")
    );
    assert!(!req.headers.contains_key("x-api-key"));
    let payload = req.json.as_ref().expect("JSON request");
    assert_eq!(payload["model"], "gpt-4.1-mini");
    assert_eq!(payload["stream"], true);
    assert_eq!(payload["instructions"], "Be exact.");
    assert_eq!(payload["max_output_tokens"], 321);
    assert_eq!(payload["temperature"], 0.25);
    let input = payload["input"].as_array().expect("input array");
    assert_eq!(input.len(), 3);
    assert_eq!(input[0]["role"], "user");
    assert_eq!(input[0]["content"], "Earlier question");
    assert_eq!(input[1]["role"], "assistant");
    assert_eq!(input[1]["content"], "Earlier answer");
    assert_eq!(input[2]["role"], "user");
    let current = input[2]["content"].as_str().expect("current user text");
    assert!(current.contains("Diagnose this"));
    assert!(current.contains("explicit terminal line"));
    assert!(payload.get("messages").is_none());
    assert!(payload.get("system").is_none());
    assert!(payload.get("max_tokens").is_none());
    for forbidden in ["previous_response_id", "tools", "background", "reasoning"] {
        assert!(payload.get(forbidden).is_none(), "unexpected {forbidden}");
    }
}

#[test]
fn openai_responses_omits_authorization_for_missing_empty_and_blank_keys() {
    let server = MockAiServer::start();
    let provider = responses_provider(server.base_url("v1/responses"));
    let blank = SecretString::new("  \t  ");
    let empty = SecretString::new("");
    for key in [None, Some(&empty), Some(&blank)] {
        server.enqueue(MockResponse::openai_responses_sse("local-model", &["ok"]));
        let response = AiClient::new()
            .stream_chat(
                &provider,
                key,
                &ChatRequest::new("hello").with_system_prompt(""),
                Arc::new(AtomicBool::new(false)),
                |_| {},
            )
            .expect("keyless local Responses succeeds");
        assert_eq!(response.content, "ok");
    }
    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 3);
    for request in recorded {
        assert_eq!(request.path, "/v1/responses");
        assert!(!request.headers.contains_key("authorization"));
        assert!(request.json.expect("JSON").get("instructions").is_none());
    }
}

#[test]
fn openai_responses_rejects_incomplete_empty_and_error_streams_without_leaking_keys() {
    let server = MockAiServer::start();
    let provider = responses_provider(server.base_url("v1"));
    let client = AiClient::new();
    let secret = "sk-responses-do-not-leak-719";
    let key = SecretString::new(secret);

    let delta = json!({"type":"response.output_text.delta","delta":"partial"});
    let cases = vec![
        (
            vec![SseFrame::immediate(format!("data: {delta}\n\n"))],
            "early EOF",
        ),
        (
            vec![SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "type":"response.completed",
                    "response":{"status":"completed","model":"gpt-4.1-mini","output_text":"full only"}
                })
            ))],
            "completed without deltas",
        ),
        (
            vec![SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "type":"response.failed",
                    "response":{"status":"failed","error":{"message":format!("failed with {secret}")}}
                })
            ))],
            "failed",
        ),
        (
            vec![SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "type":"response.incomplete",
                    "response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}
                })
            ))],
            "incomplete",
        ),
        (
            vec![SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "type":"error",
                    "error":{"code":"invalid_api_key","message":format!("bad key {secret}")}
                })
            ))],
            "error",
        ),
    ];

    for (frames, label) in cases {
        server.enqueue(MockResponse::SseStream {
            header_delay: Duration::ZERO,
            frames,
            tail_delay: Duration::ZERO,
        });
        let err = client
            .stream_chat(
                &provider,
                Some(&key),
                &ChatRequest::new("hello"),
                Arc::new(AtomicBool::new(false)),
                |_| {},
            )
            .expect_err(label);
        assert!(
            !format!("{err} | {err:?}").contains(secret),
            "{label}: {err}"
        );
        match label {
            "early EOF" | "completed without deltas" => {
                assert!(
                    matches!(err, AiError::InvalidResponse { .. }),
                    "{label}: {err:?}"
                );
            }
            "error" => assert!(matches!(err, AiError::Authentication { .. }), "{err:?}"),
            _ => assert!(matches!(err, AiError::Provider { .. }), "{label}: {err:?}"),
        }
    }
}

#[test]
fn openai_responses_cancellation_interrupts_a_stalled_stream() {
    let server = MockAiServer::start();
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
            ),
            SseFrame::delayed(
                Duration::from_secs(10),
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
            ),
        ],
        tail_delay: Duration::ZERO,
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let trigger = Arc::clone(&cancel);
    let mut deltas = Vec::new();
    let started = Instant::now();
    let err = AiClient::new()
        .stream_chat(
            &responses_provider(server.base_url("v1")),
            None,
            &ChatRequest::new("hello"),
            cancel,
            |event| {
                if let StreamEvent::TextDelta(delta) = event {
                    deltas.push(delta);
                    let trigger = Arc::clone(&trigger);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(20));
                        trigger.store(true, Ordering::SeqCst);
                    });
                }
            },
        )
        .expect_err("cancelled");
    assert_eq!(err, AiError::Cancelled);
    assert_eq!(deltas, vec!["partial"]);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn openai_responses_json_fallback_reads_aggregate_and_all_message_blocks() {
    let server = MockAiServer::start();
    let provider = responses_provider(server.base_url("v1"));
    let client = AiClient::new();

    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "status":"completed",
            "model":"gpt-4.1-mini",
            "output_text":"aggregate reply",
            "output":[{"type":"message","content":[{"type":"output_text","text":"ignored duplicate"}]}]
        })
        .to_string(),
    });
    let aggregate = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("hello"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("aggregate output_text");
    assert_eq!(aggregate.content, "aggregate reply");
    assert_eq!(aggregate.model.as_deref(), Some("gpt-4.1-mini"));

    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "status":"completed",
            "model":"gpt-4.1-mini",
            "output":[
                {"type":"reasoning","summary":[]},
                {"type":"message","content":[
                    {"type":"refusal","refusal":"not used"},
                    {"type":"output_text","text":"first "}
                ]},
                {"type":"message","content":[{"type":"output_text","text":"second"}]}
            ]
        })
        .to_string(),
    });
    let blocks = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("hello"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("message output blocks");
    assert_eq!(blocks.content, "first second");

    for body in [
        json!({"status":"completed","output_text":"   "}),
        json!({"status":"failed","error":{"message":"generation failed"}}),
        json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}),
        json!({"status":"completed"}),
        json!({"status":"completed","output":[{"type":"message","content":[{"type":"output_text"}]}]}),
    ] {
        server.enqueue(MockResponse::Json {
            status: 200,
            headers: Vec::new(),
            body: body.to_string(),
        });
        let err = client
            .stream_chat(
                &provider,
                None,
                &ChatRequest::new("hello"),
                Arc::new(AtomicBool::new(false)),
                |_| {},
            )
            .expect_err("empty, unsuccessful, or malformed JSON must fail");
        assert!(
            matches!(
                err,
                AiError::InvalidResponse { .. } | AiError::Provider { .. }
            ),
            "{err:?}"
        );
    }
}

#[test]
fn test_connection_succeeds_across_all_three_protocols_with_minimal_payload_and_headers() {
    let server = MockAiServer::start();
    let client = AiClient::new();
    let cancel = AtomicBool::new(false);

    // 1. OpenAI Compatible (SSE)
    server.enqueue(MockResponse::openai_sse("gpt-4.1-mini", &["pong"]));
    let openai = openai_provider(server.base_url("v1"));
    let openai_key = SecretString::new("sk-openai-probe-secret-111");
    let elapsed = client
        .test_connection(&openai, Some(&openai_key), &cancel)
        .expect("OpenAI Compatible SSE probe succeeds");
    assert!(
        elapsed < 5_000,
        "unexpectedly slow loopback probe: {elapsed}ms"
    );

    // 2. OpenAI Compatible (non-streaming JSON)
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "model": "gpt-4.1-mini",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "" },
                "finish_reason": "length"
            }]
        })
        .to_string(),
    });
    client
        .test_connection(&openai, None, &cancel)
        .expect("OpenAI Compatible JSON probe succeeds without api key");

    // 3. OpenAI Responses (SSE)
    server.enqueue(MockResponse::openai_responses_sse(
        "gpt-4.1-mini",
        &["pong"],
    ));
    let responses = responses_provider(server.base_url("v1"));
    let responses_key = SecretString::new("sk-responses-probe-secret-222");
    let elapsed = client
        .test_connection(&responses, Some(&responses_key), &cancel)
        .expect("OpenAI Responses SSE probe succeeds");
    assert!(
        elapsed < 5_000,
        "unexpectedly slow loopback probe: {elapsed}ms"
    );

    // 4. OpenAI Responses hitting the 16-token probe cap (SSE & JSON) still proves connectivity.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![SseFrame::immediate(format!(
            "event: response.incomplete\ndata: {}\n\n",
            json!({
                "type": "response.incomplete",
                "response": {
                    "status": "incomplete",
                    "incomplete_details": { "reason": "max_output_tokens" }
                }
            })
        ))],
        tail_delay: Duration::ZERO,
    });
    client
        .test_connection(&responses, Some(&responses_key), &cancel)
        .expect("OpenAI Responses SSE max_output_tokens probe succeeds");

    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "status": "incomplete",
            "incomplete_details": { "reason": "max_output_tokens" }
        })
        .to_string(),
    });
    client
        .test_connection(&responses, Some(&responses_key), &cancel)
        .expect("OpenAI Responses JSON max_output_tokens probe succeeds");

    // 5. Anthropic (SSE + JSON)
    server.enqueue(MockResponse::anthropic_sse(
        "claude-sonnet-4-20250514",
        &["p"],
    ));
    let anthropic = anthropic_provider(server.base_url(""));
    let anthropic_key = SecretString::new("sk-ant-probe-secret-333");
    let elapsed = client
        .test_connection(&anthropic, Some(&anthropic_key), &cancel)
        .expect("Anthropic SSE probe succeeds");
    assert!(
        elapsed < 5_000,
        "unexpectedly slow loopback probe: {elapsed}ms"
    );

    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "model": "claude-sonnet-4-20250514",
            "content": [{ "type": "text", "text": "p" }],
            "stop_reason": "max_tokens"
        })
        .to_string(),
    });
    client
        .test_connection(&anthropic, Some(&anthropic_key), &cancel)
        .expect("Anthropic JSON probe succeeds");

    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 7);

    // Verify OpenAI Compatible request shape & headers.
    let req_openai = &recorded[0];
    assert_eq!(req_openai.method, "POST");
    assert_eq!(req_openai.path, "/v1/chat/completions");
    assert_eq!(
        req_openai.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-openai-probe-secret-111")
    );
    assert!(!req_openai.headers.contains_key("x-api-key"));
    let payload_openai = req_openai.json.as_ref().expect("openai json");
    assert_eq!(payload_openai["model"], "gpt-4.1-mini");
    assert_eq!(payload_openai["max_tokens"], 1);
    assert_eq!(
        payload_openai["messages"],
        json!([{ "role": "user", "content": "ping" }])
    );
    assert!(payload_openai.get("tools").is_none());

    // Keyless OpenAI probe omits Authorization header.
    assert!(!recorded[1].headers.contains_key("authorization"));

    // Verify OpenAI Responses request shape & headers.
    let req_responses = &recorded[2];
    assert_eq!(req_responses.method, "POST");
    assert_eq!(req_responses.path, "/v1/responses");
    assert_eq!(
        req_responses
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer sk-responses-probe-secret-222")
    );
    assert!(!req_responses.headers.contains_key("x-api-key"));
    let payload_responses = req_responses.json.as_ref().expect("responses json");
    assert_eq!(payload_responses["model"], "gpt-4.1-mini");
    assert_eq!(payload_responses["max_output_tokens"], 16);
    assert_eq!(
        payload_responses["input"],
        json!([{ "role": "user", "content": "ping" }])
    );
    assert!(payload_responses.get("instructions").is_none());
    assert!(payload_responses.get("tools").is_none());

    // Verify Anthropic request shape & headers.
    let req_anthropic = &recorded[5];
    assert_eq!(req_anthropic.method, "POST");
    assert_eq!(req_anthropic.path, "/v1/messages");
    assert_eq!(
        req_anthropic.headers.get("x-api-key").map(String::as_str),
        Some("sk-ant-probe-secret-333")
    );
    assert_eq!(
        req_anthropic
            .headers
            .get("anthropic-version")
            .map(String::as_str),
        Some(ANTHROPIC_API_VERSION)
    );
    assert!(!req_anthropic.headers.contains_key("authorization"));
    let payload_anthropic = req_anthropic.json.as_ref().expect("anthropic json");
    assert_eq!(payload_anthropic["model"], "claude-sonnet-4-20250514");
    assert_eq!(payload_anthropic["max_tokens"], 1);
    assert_eq!(
        payload_anthropic["messages"],
        json!([{ "role": "user", "content": "ping" }])
    );
    assert!(payload_anthropic.get("system").is_none());
    assert!(payload_anthropic.get("tools").is_none());
}

#[test]
fn test_connection_rejects_unconfirmed_non_loopback_http_without_network_io() {
    let raw_unconfirmed = r#"{
        "id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
        "name": "LAN Proxy",
        "protocol": "openai_compatible",
        "base_url": "http://10.0.0.15:8080/v1",
        "model": "llama3",
        "allow_insecure_http": false
    }"#;
    let unconfirmed: AiProviderConfig = serde_json::from_str(raw_unconfirmed).expect("decodes");
    let secret = SecretString::new("sk-never-sent-over-plaintext-http");
    let cancel = AtomicBool::new(false);

    let err = AiClient::new()
        .test_connection(&unconfirmed, Some(&secret), &cancel)
        .expect_err("unconfirmed non-loopback http must be rejected");
    assert_eq!(
        err,
        AiError::InsecureHttpNotConfirmed {
            host: "10.0.0.15".to_owned(),
        }
    );
    let rendered = format!("{err} | {err:?}");
    assert!(!rendered.contains(secret.expose()), "{rendered}");
}

#[test]
fn test_connection_honors_cancellation_before_and_during_request() {
    let server = MockAiServer::start();
    let provider = openai_provider(server.base_url("v1"));
    let client = AiClient::new();

    // 1. Pre-cancelled flag performs zero network I/O.
    let pre_cancel = AtomicBool::new(true);
    let err = client
        .test_connection(&provider, None, &pre_cancel)
        .expect_err("pre-cancelled probe must fail");
    assert_eq!(err, AiError::Cancelled);
    assert!(server.recorded_requests().is_empty());

    // 2. Cancellation while awaiting response headers aborts promptly.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::from_secs(10),
        frames: vec![SseFrame::immediate("data: [DONE]\n\n")],
        tail_delay: Duration::ZERO,
    });
    let cancel_headers = Arc::new(AtomicBool::new(false));
    let cancel_headers_bg = Arc::clone(&cancel_headers);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        cancel_headers_bg.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let err = client
        .test_connection(&provider, None, &cancel_headers)
        .expect_err("cancelled awaiting headers");
    stopper.join().expect("join");
    assert_eq!(err, AiError::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "header cancel took too long: {:?}",
        started.elapsed()
    );

    // 3. Cancellation while waiting mid-stream aborts promptly.
    let first_chunk = format!(
        "data: {}\n\n",
        json!({
            "model": "gpt-4.1-mini",
            "choices": [{ "index": 0, "delta": { "content": "p" }, "finish_reason": null }]
        })
    );
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(first_chunk),
            SseFrame::delayed(Duration::from_secs(10), "data: [DONE]\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });
    let cancel_stream = Arc::new(AtomicBool::new(false));
    let cancel_stream_bg = Arc::clone(&cancel_stream);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        cancel_stream_bg.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let err = client
        .test_connection(&provider, None, &cancel_stream)
        .expect_err("cancelled mid-stream");
    stopper.join().expect("join");
    assert_eq!(err, AiError::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "mid-stream cancel took too long: {:?}",
        started.elapsed()
    );
}

#[test]
fn test_connection_redacts_api_key_across_auth_provider_invalid_timeout_and_unreachable_errors() {
    let server = MockAiServer::start();
    let openai = openai_provider(server.base_url("v1"));
    let responses = responses_provider(server.base_url("v1"));
    let anthropic = anthropic_provider(server.base_url(""));
    let secret_raw = "sk-probe-secret-must-never-leak-987654";
    let api_key = SecretString::new(secret_raw);
    let cancel = AtomicBool::new(false);
    let client = AiClient::new();

    let assert_no_leak = |label: &str, err: &AiError| {
        let rendered = format!("{err} | {err:?}");
        assert!(
            !rendered.contains(secret_raw),
            "{label}: API key leaked into error: {rendered}"
        );
    };

    // 1. Auth failures (401 / 403) echoing the raw API key across all 3 protocols.
    for (label, provider, status) in [
        ("openai 401", &openai, 401u16),
        ("responses 403", &responses, 403u16),
        ("anthropic 401", &anthropic, 401u16),
    ] {
        server.enqueue(MockResponse::Json {
            status,
            headers: Vec::new(),
            body: json!({
                "error": {
                    "message": format!("Invalid credentials for key {secret_raw}")
                }
            })
            .to_string(),
        });
        let err = client
            .test_connection(provider, Some(&api_key), &cancel)
            .expect_err(label);
        assert!(
            matches!(err, AiError::Authentication { status: s, .. } if s == status),
            "{label}: {err:?}"
        );
        assert_no_leak(label, &err);
        assert!(err.to_string().contains("[REDACTED]"), "{label}: {err}");
    }

    // 2. Provider 500 echoing key + 429 rate limit echoing key.
    server.enqueue(MockResponse::Json {
        status: 500,
        headers: Vec::new(),
        body: json!({ "error": { "message": format!("Backend failure with {secret_raw}") } })
            .to_string(),
    });
    let err = client
        .test_connection(&openai, Some(&api_key), &cancel)
        .expect_err("500");
    assert!(
        matches!(err, AiError::Provider { status: 500, .. }),
        "{err:?}"
    );
    assert_no_leak("500", &err);
    assert!(err.to_string().contains("[REDACTED]"), "{err}");

    server.enqueue(MockResponse::Json {
        status: 429,
        headers: vec![("Retry-After".to_owned(), "15".to_owned())],
        body: json!({ "error": { "message": format!("Rate limited {secret_raw}") } }).to_string(),
    });
    let err = client
        .test_connection(&anthropic, Some(&api_key), &cancel)
        .expect_err("429");
    assert!(
        matches!(
            err,
            AiError::RateLimited {
                status: 429,
                retry_after_secs: Some(15),
                ..
            }
        ),
        "{err:?}"
    );
    assert_no_leak("429", &err);
    assert!(err.to_string().contains("[REDACTED]"), "{err}");

    // 3. Invalid responses (HTML 200, malformed JSON, unexpected Responses status echoing key).
    server.enqueue(MockResponse::Raw {
        status: 200,
        content_type: Some("text/html; charset=utf-8".to_owned()),
        headers: Vec::new(),
        body: format!("<html>login failed for {secret_raw}</html>"),
    });
    let err = client
        .test_connection(&openai, Some(&api_key), &cancel)
        .expect_err("html 200");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");
    assert_no_leak("html 200", &err);

    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({ "status": format!("unexpected-{secret_raw}") }).to_string(),
    });
    let err = client
        .test_connection(&responses, Some(&api_key), &cancel)
        .expect_err("unexpected responses status");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");
    assert_no_leak("unexpected responses status", &err);
    assert!(err.to_string().contains("[REDACTED]"), "{err}");

    server.enqueue(MockResponse::Raw {
        status: 200,
        content_type: Some("application/json".to_owned()),
        headers: Vec::new(),
        body: "{not-json".to_owned(),
    });
    let err = client
        .test_connection(&anthropic, Some(&api_key), &cancel)
        .expect_err("malformed json");
    assert!(matches!(err, AiError::InvalidResponse { .. }), "{err:?}");
    assert_no_leak("malformed json", &err);

    // 4. Timeout with short client timeout.
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::from_millis(400),
        frames: vec![SseFrame::immediate("data: [DONE]\n\n")],
        tail_delay: Duration::ZERO,
    });
    let fast_client = AiClient::with_timeouts(AiTimeouts {
        connect: Duration::from_secs(2),
        response_headers: Duration::from_millis(80),
        idle_read: Duration::from_millis(80),
    });
    let err = fast_client
        .test_connection(&openai, Some(&api_key), &cancel)
        .expect_err("timeout");
    assert_eq!(err, AiError::Timeout);
    assert_no_leak("timeout", &err);

    // 5. Dropped connection -> Network error without key leak.
    server.enqueue(MockResponse::DropConnection);
    let err = client
        .test_connection(&openai, Some(&api_key), &cancel)
        .expect_err("drop connection");
    assert!(matches!(err, AiError::Network { .. }), "{err:?}");
    assert_no_leak("drop connection", &err);

    // 6. Unreachable closed loopback port -> Network error without key leak.
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("ephemeral");
        listener.local_addr().expect("addr").port()
    };
    let unreachable = openai_provider(format!("http://127.0.0.1:{closed_port}/v1"));
    let err = client
        .test_connection(&unreachable, Some(&api_key), &cancel)
        .expect_err("unreachable endpoint");
    assert!(matches!(err, AiError::Network { .. }), "{err:?}");
    assert_no_leak("unreachable endpoint", &err);
}

#[test]
fn recent_terminal_output_chip_renders_and_summarizes() {
    let chip = ContextChip::RecentTerminalOutput {
        label: Some("prod-web".to_owned()),
        lines: 42,
        text: "nginx: [emerg] bind() to 0.0.0.0:80 failed".to_owned(),
        unredacted: false,
    };
    assert_eq!(chip.summary_label(), "prod-web (42 lines)");
    let block = chip.render_block();
    assert!(block.starts_with("### Recent Terminal Output (prod-web)\n```text\n"));
    assert!(block.contains("bind() to 0.0.0.0:80 failed"));
}

#[test]
fn thinking_deltas_stream_across_openai_responses_and_anthropic() {
    let server = MockAiServer::start();
    let client = AiClient::new();
    let cancel = Arc::new(AtomicBool::new(false));

    // OpenAI-compatible reasoning_content (DeepSeek / OpenRouter / vLLM)
    let openai = openai_provider(server.base_url("v1"));
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Check port 80.\"}}]}\n\n",
            ),
            SseFrame::immediate(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Run `ss -tulpn`.\"},\"finish_reason\":\"stop\"}]}\n\n",
            ),
            SseFrame::immediate("data: [DONE]\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });
    let mut events = Vec::new();
    let resp = client
        .stream_chat(
            &openai,
            None,
            &ChatRequest::new("why?"),
            Arc::clone(&cancel),
            |ev| events.push(ev),
        )
        .expect("openai thinking stream");
    assert_eq!(resp.thinking, "Check port 80.");
    assert_eq!(resp.content, "Run `ss -tulpn`.");
    assert!(events.contains(&StreamEvent::ThinkingDelta("Check port 80.".to_owned())));

    // Anthropic thinking_delta + text_delta
    let anthropic = anthropic_provider(server.base_url(""));
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate("event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet\"}}\n\n"),
            SseFrame::immediate("event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Inspecting logs\"}}\n\n"),
            SseFrame::immediate("event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Check nginx.\"}}\n\n"),
            SseFrame::immediate("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });
    let mut anthro_events = Vec::new();
    let resp2 = client
        .stream_chat(
            &anthropic,
            None,
            &ChatRequest::new("why?"),
            Arc::clone(&cancel),
            |ev| anthro_events.push(ev),
        )
        .expect("anthropic thinking stream");
    assert_eq!(resp2.thinking, "Inspecting logs");
    assert_eq!(resp2.content, "Check nginx.");
    assert!(anthro_events.contains(&StreamEvent::ThinkingDelta("Inspecting logs".to_owned())));
}

#[test]
fn list_models_discovers_and_sorts_models_and_enforces_http_guard() {
    assert!(matches!(
        crate::resolve_models_url(
            AiProtocol::OpenAiCompatible,
            "http://api.example.com/v1",
            false
        ),
        Err(AiError::InsecureHttpNotConfirmed { .. })
    ));
    assert_eq!(
        crate::resolve_models_url(
            AiProtocol::OpenAiCompatible,
            "https://api.openai.com/v1/chat/completions",
            false
        )
        .expect("openai models url"),
        "https://api.openai.com/v1/models"
    );
    assert_eq!(
        crate::resolve_models_url(AiProtocol::Anthropic, "https://api.anthropic.com", false)
            .expect("anthropic models url"),
        "https://api.anthropic.com/v1/models"
    );

    let server = MockAiServer::start();
    let client = AiClient::new();
    let cancel = AtomicBool::new(false);
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "data": [
                { "id": "gpt-4.1" },
                { "id": "gpt-4.1-mini" },
                { "id": "gpt-4.1" }
            ]
        })
        .to_string(),
    });
    let models = client
        .list_models(
            AiProtocol::OpenAiCompatible,
            &server.base_url("v1"),
            false,
            None,
            &cancel,
        )
        .expect("list models");
    assert_eq!(models, vec!["gpt-4.1", "gpt-4.1-mini"]);
}

fn sample_tools() -> Vec<AiToolSpec> {
    vec![
        AiToolSpec::new(
            "read_terminal_output",
            "Read recent redacted output from a terminal session.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "lines": { "type": "integer" }
                },
                "required": ["session_id"]
            }),
        ),
        AiToolSpec::new(
            "list_hosts",
            "List saved non-secret hosts.",
            json!({
                "type": "object",
                "properties": {}
            }),
        ),
    ]
}

#[test]
fn pure_chat_omits_tools_and_mcp_servers_across_all_three_protocols() {
    let openai = openai_provider("http://127.0.0.1:8080/v1".to_owned());
    let responses = responses_provider("http://127.0.0.1:8080/v1".to_owned());
    let anthropic = anthropic_provider("http://127.0.0.1:8080".to_owned());

    for provider in [&openai, &responses, &anthropic] {
        let payload = AiClient::build_payload(provider, &ChatRequest::new("Explain TCP TIME_WAIT"))
            .expect("pure chat payload");
        let obj = payload.as_object().expect("json object");
        assert!(
            !obj.contains_key("tools"),
            "Pure Chat must never emit tools for {:?}: {payload}",
            provider.protocol()
        );
        assert!(
            !obj.contains_key("mcp_servers"),
            "Pure Chat must never emit mcp_servers for {:?}: {payload}",
            provider.protocol()
        );
        let wire = serde_json::to_string(&payload).expect("serialize");
        assert!(!wire.contains("mcp_servers"), "{wire}");
    }
}

#[test]
fn model_override_and_reasoning_effort_serialize_across_all_three_protocols() {
    let openai = openai_provider("http://127.0.0.1:8080/v1".to_owned());
    let responses = responses_provider("http://127.0.0.1:8080/v1".to_owned());
    let anthropic = anthropic_provider("http://127.0.0.1:8080".to_owned());

    // OpenAI Compatible: model_override + reasoning_effort + stream_options.include_usage
    let req_openai = ChatRequest::new("Analyze logs")
        .with_model_override("o3-mini")
        .with_reasoning_effort(AiReasoningEffort::High);
    let p_openai = AiClient::build_payload(&openai, &req_openai).expect("openai payload");
    assert_eq!(p_openai["model"], "o3-mini");
    assert_eq!(p_openai["reasoning_effort"], "high");
    assert_eq!(p_openai["stream_options"], json!({ "include_usage": true }));
    assert!(p_openai.get("tools").is_none());

    // OpenAI Responses: model_override + reasoning.effort
    let req_responses = ChatRequest::new("Analyze logs")
        .with_model_override("o4-mini")
        .with_reasoning_effort(AiReasoningEffort::Medium);
    let p_responses =
        AiClient::build_payload(&responses, &req_responses).expect("responses payload");
    assert_eq!(p_responses["model"], "o4-mini");
    assert_eq!(p_responses["reasoning"], json!({ "effort": "medium" }));
    assert!(p_responses.get("tools").is_none());

    // Anthropic: model_override + thinking.budget_tokens and max_tokens > budget_tokens
    let req_anthro_high = ChatRequest::new("Analyze logs")
        .with_model_override("claude-opus-4-20250514")
        .with_temperature(0.4)
        .with_reasoning_effort(AiReasoningEffort::High);
    let p_anthro_high =
        AiClient::build_payload(&anthropic, &req_anthro_high).expect("anthropic high payload");
    assert_eq!(p_anthro_high["model"], "claude-opus-4-20250514");
    assert_eq!(p_anthro_high["thinking"]["type"], "enabled");
    let budget = p_anthro_high["thinking"]["budget_tokens"]
        .as_u64()
        .expect("budget_tokens");
    let max_tokens = p_anthro_high["max_tokens"].as_u64().expect("max_tokens");
    assert!(
        max_tokens > budget,
        "Anthropic max_tokens ({max_tokens}) must exceed budget_tokens ({budget})"
    );
    assert!(
        p_anthro_high.get("temperature").is_none(),
        "Anthropic omits temperature when extended thinking is enabled"
    );

    // Anthropic respects larger caller max_tokens when already > budget_tokens
    let req_anthro_low = ChatRequest::new("Analyze logs")
        .with_max_tokens(8192)
        .with_reasoning_effort(AiReasoningEffort::Low);
    let p_anthro_low =
        AiClient::build_payload(&anthropic, &req_anthro_low).expect("anthropic low payload");
    assert_eq!(p_anthro_low["thinking"]["budget_tokens"], 1024);
    assert_eq!(p_anthro_low["max_tokens"], 8192);

    // Blank model_override falls back to provider.model(); invalid control char is rejected.
    let blank_override =
        AiClient::build_payload(&openai, &ChatRequest::new("hi").with_model_override("   "))
            .expect("blank falls back");
    assert_eq!(blank_override["model"], "gpt-4.1-mini");

    let bad_override = AiClient::build_payload(
        &openai,
        &ChatRequest::new("hi").with_model_override("bad\nmodel"),
    )
    .expect_err("control char rejected");
    assert!(matches!(bad_override, AiError::InvalidConfig { .. }));
}

#[test]
fn tool_definitions_and_tool_history_serialize_across_all_three_protocols() {
    let openai = openai_provider("http://127.0.0.1:8080/v1".to_owned());
    let responses = responses_provider("http://127.0.0.1:8080/v1".to_owned());
    let anthropic = anthropic_provider("http://127.0.0.1:8080".to_owned());

    // Multi-step tool loop continuation with empty prompt and parallel tool results.
    let history = vec![
        ChatMessage::user("Why is nginx down?"),
        ChatMessage::assistant_with_tool_calls(
            "",
            vec![
                AiToolCall::new(
                    "call_1",
                    "read_terminal_output",
                    r#"{"session_id":"s1","lines":50}"#,
                ),
                AiToolCall::new("call_2", "list_hosts", "{}"),
            ],
        ),
        ChatMessage::tool_result(
            "call_1",
            Some("read_terminal_output".to_owned()),
            "nginx: [emerg] bind failed",
            false,
        ),
        ChatMessage::tool_result(
            "call_2",
            Some("list_hosts".to_owned()),
            "denied by user",
            true,
        ),
    ];

    let req = ChatRequest::new("")
        .with_history(history)
        .with_tools(sample_tools());

    // 1. OpenAI Compatible
    let p_openai = AiClient::build_payload(&openai, &req).expect("openai tool payload");
    assert!(p_openai.get("mcp_servers").is_none());
    let openai_tools = p_openai["tools"].as_array().expect("tools");
    assert_eq!(openai_tools.len(), 2);
    assert_eq!(openai_tools[0]["type"], "function");
    assert_eq!(openai_tools[0]["function"]["name"], "read_terminal_output");
    let openai_msgs = p_openai["messages"].as_array().expect("messages");
    // [system, user, assistant(tool_calls), tool(call_1), tool(call_2)]
    assert_eq!(openai_msgs.len(), 5);
    assert_eq!(openai_msgs[2]["role"], "assistant");
    assert!(openai_msgs[2]["content"].is_null());
    assert_eq!(openai_msgs[2]["tool_calls"][0]["id"], "call_1");
    assert_eq!(
        openai_msgs[2]["tool_calls"][0]["function"]["name"],
        "read_terminal_output"
    );
    assert_eq!(openai_msgs[3]["role"], "tool");
    assert_eq!(openai_msgs[3]["tool_call_id"], "call_1");
    assert_eq!(openai_msgs[4]["role"], "tool");
    assert_eq!(openai_msgs[4]["tool_call_id"], "call_2");

    // 2. OpenAI Responses (flat function schema + function_call / function_call_output items)
    let p_responses = AiClient::build_payload(&responses, &req).expect("responses tool payload");
    assert!(p_responses.get("mcp_servers").is_none());
    let resp_tools = p_responses["tools"].as_array().expect("tools");
    assert_eq!(resp_tools.len(), 2);
    assert_eq!(resp_tools[0]["type"], "function");
    assert_eq!(resp_tools[0]["name"], "read_terminal_output");
    assert!(resp_tools[0].get("function").is_none());
    let resp_input = p_responses["input"].as_array().expect("input");
    assert_eq!(resp_input.len(), 5);
    assert_eq!(resp_input[1]["type"], "function_call");
    assert_eq!(resp_input[1]["call_id"], "call_1");
    assert_eq!(resp_input[2]["type"], "function_call");
    assert_eq!(resp_input[2]["call_id"], "call_2");
    assert_eq!(resp_input[3]["type"], "function_call_output");
    assert_eq!(resp_input[3]["call_id"], "call_1");
    assert_eq!(resp_input[4]["type"], "function_call_output");
    assert_eq!(resp_input[4]["call_id"], "call_2");

    // 3. Anthropic (input_schema + assistant tool_use blocks + merged user tool_result blocks)
    let p_anthro = AiClient::build_payload(&anthropic, &req).expect("anthropic tool payload");
    assert!(p_anthro.get("mcp_servers").is_none());
    let anthro_tools = p_anthro["tools"].as_array().expect("tools");
    assert_eq!(anthro_tools.len(), 2);
    assert_eq!(anthro_tools[0]["name"], "read_terminal_output");
    assert!(anthro_tools[0]["input_schema"].is_object());
    let anthro_msgs = p_anthro["messages"].as_array().expect("messages");
    // [user, assistant([tool_use, tool_use]), user([tool_result, tool_result])]
    assert_eq!(anthro_msgs.len(), 3);
    assert_eq!(anthro_msgs[1]["role"], "assistant");
    assert_eq!(anthro_msgs[1]["content"][0]["type"], "tool_use");
    assert_eq!(anthro_msgs[1]["content"][0]["id"], "call_1");
    assert_eq!(
        anthro_msgs[1]["content"][0]["input"],
        json!({"session_id": "s1", "lines": 50})
    );
    assert_eq!(anthro_msgs[2]["role"], "user");
    let results = anthro_msgs[2]["content"]
        .as_array()
        .expect("merged results");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["type"], "tool_result");
    assert_eq!(results[0]["tool_use_id"], "call_1");
    assert!(results[0].get("is_error").is_none());
    assert_eq!(results[1]["type"], "tool_result");
    assert_eq!(results[1]["tool_use_id"], "call_2");
    assert_eq!(results[1]["is_error"], true);
}

#[test]
fn openai_compatible_parses_streaming_and_json_tool_calls_usage_and_finish_reasons() {
    let server = MockAiServer::start();
    let provider = openai_provider(server.base_url("v1"));
    let client = AiClient::new();

    // 1. Streaming SSE with parallel tool calls + trailing usage-only chunk
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "model": "gpt-4.1",
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_read_1",
                                "type": "function",
                                "function": { "name": "read_terminal_output", "arguments": "{\"session_id\":" }
                            }]
                        },
                        "finish_reason": null
                    }]
                })
            )),
            SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "model": "gpt-4.1",
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "tool_calls": [
                                {
                                    "index": 0,
                                    "function": { "arguments": "\"sess-9\"}" }
                                },
                                {
                                    "index": 1,
                                    "id": "call_hosts_2",
                                    "type": "function",
                                    "function": { "name": "list_hosts", "arguments": "{}" }
                                }
                            ]
                        },
                        "finish_reason": null
                    }]
                })
            )),
            SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "model": "gpt-4.1",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]
                })
            )),
            SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "model": "gpt-4.1",
                    "choices": [],
                    "usage": { "prompt_tokens": 120, "completion_tokens": 35, "total_tokens": 155 }
                })
            )),
            SseFrame::immediate("data: [DONE]\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });

    let mut events = Vec::new();
    let sse_res = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Check active session").with_tools(sample_tools()),
            Arc::new(AtomicBool::new(false)),
            |ev| events.push(ev),
        )
        .expect("openai tool SSE");

    assert_eq!(sse_res.content, "");
    assert_eq!(sse_res.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(
        sse_res.usage,
        Some(AiTokenUsage {
            input_tokens: 120,
            output_tokens: 35,
            total_tokens: 155,
        })
    );
    assert_eq!(
        sse_res.tool_calls,
        vec![
            AiToolCall::new(
                "call_read_1",
                "read_terminal_output",
                r#"{"session_id":"sess-9"}"#,
            ),
            AiToolCall::new("call_hosts_2", "list_hosts", "{}"),
        ]
    );
    assert!(events.iter().any(|ev| matches!(
        ev,
        StreamEvent::ToolCallDelta {
            index: 0,
            id: Some(id),
            name: Some(name),
            ..
        } if id == "call_read_1" && name == "read_terminal_output"
    )));

    // 2. Non-streaming JSON with reasoning_content, tool_calls, and usage
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "model": "deepseek-reasoner",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "reasoning_content": "Need host list first.",
                    "tool_calls": [{
                        "id": "call_json_1",
                        "type": "function",
                        "function": { "name": "list_hosts", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": { "prompt_tokens": 50, "completion_tokens": 12, "total_tokens": 62 }
        })
        .to_string(),
    });
    let json_res = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("List hosts").with_tools(sample_tools()),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("openai tool JSON");
    assert_eq!(json_res.thinking, "Need host list first.");
    assert_eq!(json_res.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(json_res.tool_calls.len(), 1);
    assert_eq!(json_res.tool_calls[0].id, "call_json_1");
    assert_eq!(
        json_res.usage,
        Some(AiTokenUsage {
            input_tokens: 50,
            output_tokens: 12,
            total_tokens: 62,
        })
    );
}

#[test]
fn openai_responses_parses_streaming_tool_calls_usage_truncation_and_empty_text_tool_turns() {
    let server = MockAiServer::start();
    let provider = responses_provider(server.base_url("v1"));
    let client = AiClient::new();

    // 1. Tool-call-only streaming turn (empty text MUST succeed) + reasoning + usage
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(format!(
                "event: response.reasoning_summary_text.delta\ndata: {}\n\n",
                json!({
                    "type": "response.reasoning_summary_text.delta",
                    "delta": "Inspecting terminal output."
                })
            )),
            SseFrame::immediate(format!(
                "event: response.output_item.added\ndata: {}\n\n",
                json!({
                    "type": "response.output_item.added",
                    "output_index": 1,
                    "item": {
                        "id": "fc_item_1",
                        "type": "function_call",
                        "call_id": "call_resp_1",
                        "name": "read_terminal_output",
                        "arguments": ""
                    }
                })
            )),
            SseFrame::immediate(format!(
                "event: response.function_call_arguments.delta\ndata: {}\n\n",
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": "fc_item_1",
                    "output_index": 1,
                    "delta": "{\"session_id\":"
                })
            )),
            SseFrame::immediate(format!(
                "event: response.function_call_arguments.delta\ndata: {}\n\n",
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": "fc_item_1",
                    "output_index": 1,
                    "delta": "\"s-42\"}"
                })
            )),
            SseFrame::immediate(format!(
                "event: response.function_call_arguments.done\ndata: {}\n\n",
                json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": "fc_item_1",
                    "output_index": 1,
                    "arguments": "{\"session_id\":\"s-42\"}"
                })
            )),
            SseFrame::immediate(format!(
                "event: response.output_item.done\ndata: {}\n\n",
                json!({
                    "type": "response.output_item.done",
                    "output_index": 1,
                    "item": {
                        "id": "fc_item_1",
                        "type": "function_call",
                        "call_id": "call_resp_1",
                        "name": "read_terminal_output",
                        "arguments": "{\"session_id\":\"s-42\"}"
                    }
                })
            )),
            SseFrame::immediate(format!(
                "event: response.completed\ndata: {}\n\n",
                json!({
                    "type": "response.completed",
                    "response": {
                        "id": "resp_1",
                        "status": "completed",
                        "model": "o4-mini",
                        "usage": { "input_tokens": 210, "output_tokens": 44, "total_tokens": 254 }
                    }
                })
            )),
        ],
        tail_delay: Duration::ZERO,
    });

    let mut events = Vec::new();
    let res = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Check session").with_tools(sample_tools()),
            Arc::new(AtomicBool::new(false)),
            |ev| events.push(ev),
        )
        .expect("responses tool-call-only SSE succeeds");

    assert_eq!(res.content, "");
    assert_eq!(res.thinking, "Inspecting terminal output.");
    assert_eq!(res.model.as_deref(), Some("o4-mini"));
    assert_eq!(res.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(
        res.usage,
        Some(AiTokenUsage {
            input_tokens: 210,
            output_tokens: 44,
            total_tokens: 254,
        })
    );
    assert_eq!(
        res.tool_calls,
        vec![AiToolCall::new(
            "call_resp_1",
            "read_terminal_output",
            r#"{"session_id":"s-42"}"#,
        )]
    );
    assert!(events.contains(&StreamEvent::ThinkingDelta(
        "Inspecting terminal output.".to_owned()
    )));
    assert!(events.iter().any(|ev| matches!(
        ev,
        StreamEvent::ToolCallDelta {
            index: 0,
            id: Some(id),
            name: Some(name),
            ..
        } if id == "call_resp_1" && name == "read_terminal_output"
    )));

    // 2. Truncated SSE stream (partial text + response.incomplete max_output_tokens) -> FinishReason::Length
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(format!(
                "event: response.output_text.delta\ndata: {}\n\n",
                json!({
                    "type": "response.output_text.delta",
                    "delta": "Partial explanation before hitting token cap..."
                })
            )),
            SseFrame::immediate(format!(
                "event: response.incomplete\ndata: {}\n\n",
                json!({
                    "type": "response.incomplete",
                    "response": {
                        "status": "incomplete",
                        "model": "gpt-4.1-mini",
                        "incomplete_details": { "reason": "max_output_tokens" },
                        "usage": { "input_tokens": 30, "output_tokens": 100, "total_tokens": 130 }
                    }
                })
            )),
        ],
        tail_delay: Duration::ZERO,
    });

    let truncated = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Write a long guide"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("partial output with max_output_tokens returns Length");
    assert_eq!(
        truncated.content,
        "Partial explanation before hitting token cap..."
    );
    assert_eq!(truncated.finish_reason, Some(FinishReason::Length));
    assert_eq!(
        truncated.usage,
        Some(AiTokenUsage {
            input_tokens: 30,
            output_tokens: 100,
            total_tokens: 130,
        })
    );
}

#[test]
fn openai_responses_non_streaming_json_parses_reasoning_tool_calls_usage_and_truncation() {
    let server = MockAiServer::start();
    let provider = responses_provider(server.base_url("v1"));
    let client = AiClient::new();

    // 1. Non-streaming reasoning blocks + message text + usage
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "status": "completed",
            "model": "o3",
            "output": [
                {
                    "type": "reasoning",
                    "summary": [
                        { "type": "summary_text", "text": "Step 1: check socket state." },
                        { "type": "summary_text", "text": "Step 2: verify systemd unit." }
                    ]
                },
                {
                    "type": "message",
                    "content": [{ "type": "output_text", "text": "Run `systemctl status nginx`." }]
                }
            ],
            "usage": { "input_tokens": 64, "output_tokens": 28, "total_tokens": 92 }
        })
        .to_string(),
    });
    let mut events = Vec::new();
    let res = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Check nginx"),
            Arc::new(AtomicBool::new(false)),
            |ev| events.push(ev),
        )
        .expect("responses non-streaming reasoning");
    assert_eq!(
        res.thinking,
        "Step 1: check socket state.\nStep 2: verify systemd unit."
    );
    assert_eq!(res.content, "Run `systemctl status nginx`.");
    assert_eq!(res.finish_reason, Some(FinishReason::Stop));
    assert_eq!(
        res.usage,
        Some(AiTokenUsage {
            input_tokens: 64,
            output_tokens: 28,
            total_tokens: 92,
        })
    );
    assert!(events.contains(&StreamEvent::ThinkingDelta(res.thinking.clone())));

    // 2. Non-streaming tool-call-only response with reasoning block (empty text succeeds!)
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "status": "completed",
            "model": "o4-mini",
            "output": [
                {
                    "type": "reasoning",
                    "content": [{ "type": "reasoning_text", "text": "Need to list hosts first." }]
                },
                {
                    "type": "function_call",
                    "call_id": "call_fc_9",
                    "name": "list_hosts",
                    "arguments": "{}"
                }
            ],
            "usage": { "input_tokens": 40, "output_tokens": 15, "total_tokens": 55 }
        })
        .to_string(),
    });
    let tool_only = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Which hosts exist?").with_tools(sample_tools()),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("responses non-streaming tool-call-only");
    assert_eq!(tool_only.content, "");
    assert_eq!(tool_only.thinking, "Need to list hosts first.");
    assert_eq!(tool_only.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(
        tool_only.tool_calls,
        vec![AiToolCall::new("call_fc_9", "list_hosts", "{}")]
    );

    // 3. Non-streaming incomplete with partial text -> FinishReason::Length
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "status": "incomplete",
            "model": "gpt-4.1-mini",
            "incomplete_details": { "reason": "max_output_tokens" },
            "output_text": "Truncated output text",
            "usage": { "input_tokens": 20, "output_tokens": 16, "total_tokens": 36 }
        })
        .to_string(),
    });
    let incomplete_partial = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Explain"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("incomplete with partial text returns Length");
    assert_eq!(incomplete_partial.content, "Truncated output text");
    assert_eq!(incomplete_partial.finish_reason, Some(FinishReason::Length));
}

#[test]
fn anthropic_parses_streaming_and_json_tool_use_usage_and_finish_reasons() {
    let server = MockAiServer::start();
    let provider = anthropic_provider(server.base_url(""));
    let client = AiClient::new();

    // 1. Streaming SSE with message_start usage + thinking + text + 2 tool_use blocks (1 with empty input) + message_delta usage
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(format!(
                "event: message_start\ndata: {}\n\n",
                json!({
                    "type": "message_start",
                    "message": {
                        "id": "msg_1",
                        "model": "claude-sonnet-4-20250514",
                        "usage": { "input_tokens": 180, "output_tokens": 2 }
                    }
                })
            )),
            SseFrame::immediate(format!(
                "event: content_block_start\ndata: {}\n\n",
                json!({
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": { "type": "thinking", "thinking": "" }
                })
            )),
            SseFrame::immediate(format!(
                "event: content_block_delta\ndata: {}\n\n",
                json!({
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "thinking_delta", "thinking": "Checking terminal and hosts." }
                })
            )),
            SseFrame::immediate("event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n"),
            SseFrame::immediate(format!(
                "event: content_block_start\ndata: {}\n\n",
                json!({
                    "type": "content_block_start",
                    "index": 1,
                    "content_block": { "type": "text", "text": "Let me inspect that." }
                })
            )),
            SseFrame::immediate("event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n"),
            SseFrame::immediate(format!(
                "event: content_block_start\ndata: {}\n\n",
                json!({
                    "type": "content_block_start",
                    "index": 2,
                    "content_block": {
                        "type": "tool_use",
                        "id": "toolu_1",
                        "name": "read_terminal_output",
                        "input": {}
                    }
                })
            )),
            SseFrame::immediate(format!(
                "event: content_block_delta\ndata: {}\n\n",
                json!({
                    "type": "content_block_delta",
                    "index": 2,
                    "delta": { "type": "input_json_delta", "partial_json": "{\"session_id\":" }
                })
            )),
            SseFrame::immediate(format!(
                "event: content_block_delta\ndata: {}\n\n",
                json!({
                    "type": "content_block_delta",
                    "index": 2,
                    "delta": { "type": "input_json_delta", "partial_json": "\"s1\",\"lines\":40}" }
                })
            )),
            SseFrame::immediate("event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n"),
            SseFrame::immediate(format!(
                "event: content_block_start\ndata: {}\n\n",
                json!({
                    "type": "content_block_start",
                    "index": 3,
                    "content_block": {
                        "type": "tool_use",
                        "id": "toolu_2",
                        "name": "list_hosts",
                        "input": {}
                    }
                })
            )),
            SseFrame::immediate("event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":3}\n\n"),
            SseFrame::immediate(format!(
                "event: message_delta\ndata: {}\n\n",
                json!({
                    "type": "message_delta",
                    "delta": { "stop_reason": "tool_use" },
                    "usage": { "output_tokens": 58 }
                })
            )),
            SseFrame::immediate("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });

    let mut events = Vec::new();
    let sse_res = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Inspect server").with_tools(sample_tools()),
            Arc::new(AtomicBool::new(false)),
            |ev| events.push(ev),
        )
        .expect("anthropic tool_use SSE");

    assert_eq!(sse_res.thinking, "Checking terminal and hosts.");
    assert_eq!(sse_res.content, "Let me inspect that.");
    assert_eq!(sse_res.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(
        sse_res.usage,
        Some(AiTokenUsage {
            input_tokens: 180,
            output_tokens: 58,
            total_tokens: 238,
        })
    );
    assert_eq!(
        sse_res.tool_calls,
        vec![
            AiToolCall::new(
                "toolu_1",
                "read_terminal_output",
                r#"{"session_id":"s1","lines":40}"#,
            ),
            AiToolCall::new("toolu_2", "list_hosts", "{}"),
        ]
    );
    assert!(events.iter().any(|ev| matches!(
        ev,
        StreamEvent::ToolCallDelta {
            index: 0,
            id: Some(id),
            name: Some(name),
            ..
        } if id == "toolu_1" && name == "read_terminal_output"
    )));

    // 2. Non-streaming JSON with tool_use + usage + max_tokens mapping
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "model": "claude-sonnet-4-20250514",
            "content": [
                { "type": "thinking", "thinking": "Deciding tool." },
                { "type": "text", "text": "Checking." },
                {
                    "type": "tool_use",
                    "id": "toolu_json_1",
                    "name": "read_terminal_output",
                    "input": { "session_id": "s2" }
                }
            ],
            "stop_reason": "tool_use",
            "usage": { "input_tokens": 90, "output_tokens": 25 }
        })
        .to_string(),
    });
    let json_res = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Check").with_tools(sample_tools()),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("anthropic tool_use JSON");
    assert_eq!(json_res.thinking, "Deciding tool.");
    assert_eq!(json_res.content, "Checking.");
    assert_eq!(json_res.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(json_res.tool_calls.len(), 1);
    assert_eq!(json_res.tool_calls[0].id, "toolu_json_1");
    assert_eq!(
        json_res.tool_calls[0]
            .parsed_arguments()
            .expect("valid json"),
        json!({ "session_id": "s2" })
    );
    assert_eq!(
        json_res.usage,
        Some(AiTokenUsage {
            input_tokens: 90,
            output_tokens: 25,
            total_tokens: 115,
        })
    );
}

#[test]
fn anthropic_captures_thinking_signature_replays_it_in_tool_loops_and_marks_tool_cache() {
    let server = MockAiServer::start();
    let provider = AiProviderConfig::new(
        "Anthropic Local",
        AiProtocol::Anthropic,
        server.base_url("/v1"),
        "claude-sonnet-4-5",
        false,
        false,
    )
    .expect("provider");

    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            ),
            SseFrame::immediate(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Inspecting host.\"}}\n\n",
            ),
            SseFrame::immediate(
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_abc123\"}}\n\n",
            ),
            SseFrame::immediate(
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_sig_1\",\"name\":\"list_sessions\",\"input\":{}}}\n\n",
            ),
            SseFrame::immediate(
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
            ),
            SseFrame::immediate("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });

    let client = AiClient::new();
    let first = client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Check").with_tools(sample_tools()),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("anthropic signed thinking SSE");
    assert_eq!(first.thinking, "Inspecting host.");
    assert_eq!(first.thinking_signature.as_deref(), Some("sig_abc123"));

    let history = vec![
        ChatMessage::user("Check"),
        ChatMessage::assistant_with_tool_calls("", first.tool_calls.clone())
            .with_thinking_signature(Some(first.thinking), first.thinking_signature),
        ChatMessage::tool_result("toolu_sig_1", Some("list_sessions".to_owned()), "[]", false),
    ];
    let payload = AiClient::build_payload(
        &provider,
        &ChatRequest::new("")
            .with_history(history)
            .with_tools(sample_tools()),
    )
    .expect("round 2 payload");

    let assistant_blocks = payload["messages"][1]["content"]
        .as_array()
        .expect("assistant content blocks");
    assert_eq!(assistant_blocks[0]["type"], "thinking");
    assert_eq!(assistant_blocks[0]["thinking"], "Inspecting host.");
    assert_eq!(assistant_blocks[0]["signature"], "sig_abc123");
    assert_eq!(assistant_blocks[1]["type"], "tool_use");

    let tools = payload["tools"].as_array().expect("tools");
    assert_eq!(
        tools.last().expect("last tool")["cache_control"],
        json!({ "type": "ephemeral" })
    );
}

#[test]
fn file_monitor_and_snippet_chips_flow_through_stream_chat_with_redaction() {
    const SECRET: &str = "sk-live-FileMonitorSecret1234567890";
    let server = MockAiServer::start();
    let provider = openai_provider(server.base_url("v1"));
    let client = AiClient::new();

    let file_chip = ContextChip::File(
        crate::FileContext::from_bytes(
            "/etc/service/config.toml",
            crate::FileContextSource::Sftp,
            Some("web-01".to_owned()),
            format!("api_key = \"{SECRET}\"\nworkers = 4").as_bytes(),
        )
        .expect("text file"),
    );
    let monitor_chip = ContextChip::Monitor(crate::MonitorContext {
        session_label: "web-01".to_owned(),
        scope: crate::MonitorContextKind::Overview,
        focus: Some("High CPU".to_owned()),
        captured_at_ms: Some(1_700_000_000_500),
        summary: format!("CPU 94% | top: worker --token={SECRET}"),
        unredacted: false,
    });
    let snippet_chip = ContextChip::Snippet(crate::SnippetContext {
        name: "Check Nginx".to_owned(),
        folder: Some("Ops".to_owned()),
        tags: vec!["nginx".to_owned()],
        body: "nginx -t && systemctl status nginx".to_owned(),
    });

    let ctx = ExplicitContext::new()
        .with_chip(file_chip)
        .with_chip(monitor_chip)
        .with_chip(snippet_chip);

    server.enqueue(MockResponse::openai_sse("gpt-4.1-mini", &["checked"]));
    client
        .stream_chat(
            &provider,
            None,
            &ChatRequest::new("Diagnose").with_context(ctx),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("stream chat");

    let body = server.recorded_requests()[0]
        .json
        .clone()
        .expect("json")
        .to_string();
    assert!(
        !body.contains(SECRET),
        "secret leaked in wire payload: {body}"
    );
    assert!(
        body.contains(shellune_core::redact::REDACTED_PLACEHOLDER),
        "{body}"
    );
    assert!(body.contains("/etc/service/config.toml"), "{body}");
    assert!(body.contains("System Monitor Snapshot"), "{body}");
    assert!(body.contains("Check Nginx"), "{body}");
}

#[test]
fn multimodal_image_attachments_serialize_for_openai_responses_and_anthropic() {
    let img = crate::ImageAttachment {
        media_type: "image/png".to_owned(),
        base64_data: "iVBORw0KGgo=".to_owned(),
        width: Some(64),
        height: Some(32),
        byte_len: 8,
        label: Some("Screenshot".to_owned()),
    };
    let req = ChatRequest::new("").with_history(vec![
        ChatMessage::user("What is wrong in this terminal?").with_images(vec![img]),
    ]);

    // 1. OpenAI Chat Completions
    let openai = AiProviderConfig::new(
        "OpenAI",
        AiProtocol::OpenAiCompatible,
        "https://api.openai.com/v1",
        "gpt-5",
        false,
        false,
    )
    .expect("provider");
    let openai_body = AiClient::build_payload(&openai, &req).expect("openai payload");
    let openai_content = &openai_body["messages"][1]["content"];
    assert_eq!(openai_content[0]["type"], "text");
    assert_eq!(openai_content[1]["type"], "image_url");
    assert_eq!(
        openai_content[1]["image_url"]["url"],
        "data:image/png;base64,iVBORw0KGgo="
    );

    // 2. OpenAI Responses API
    let responses = AiProviderConfig::new(
        "Responses",
        AiProtocol::OpenAiResponses,
        "https://api.openai.com/v1",
        "gpt-5",
        false,
        false,
    )
    .expect("provider");
    let resp_body = AiClient::build_payload(&responses, &req).expect("responses payload");
    let resp_content = &resp_body["input"][0]["content"];
    assert_eq!(resp_content[0]["type"], "input_text");
    assert_eq!(resp_content[1]["type"], "input_image");
    assert_eq!(
        resp_content[1]["image_url"],
        "data:image/png;base64,iVBORw0KGgo="
    );

    // 3. Anthropic Messages API
    let anthropic = AiProviderConfig::new(
        "Anthropic",
        AiProtocol::Anthropic,
        "https://api.anthropic.com",
        "claude-sonnet-4-5",
        false,
        false,
    )
    .expect("provider");
    let anth_body = AiClient::build_payload(&anthropic, &req).expect("anthropic payload");
    let anth_content = &anth_body["messages"][0]["content"];
    assert_eq!(anth_content[0]["type"], "image");
    assert_eq!(anth_content[0]["source"]["type"], "base64");
    assert_eq!(anth_content[0]["source"]["media_type"], "image/png");
    assert_eq!(anth_content[0]["source"]["data"], "iVBORw0KGgo=");
    assert_eq!(anth_content[1]["type"], "text");
}
