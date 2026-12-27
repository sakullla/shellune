use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use shellune_core::{
    AiProtocol, AiProviderConfig, ConnectionRecord, HostConfig, NoteBook, NoteScope, SecretString,
};

use crate::testing::{MockAiServer, MockResponse, SseFrame};
use crate::{
    AiClient, AiError, AiTimeouts, AiTokenUsage, AiToolCall, AiToolSpec, ChatMessage, ChatRequest,
    CommandBlockContext, ContextChip, ExplicitContext, FinishReason, HostMetadataContext,
    NoteContext, StreamEvent,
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
fn a_failed_request_is_classified_and_never_shows_the_api_key() {
    const KEY: &str = "sk-super-secret-value-do-not-leak-777";
    let echoed = |status: u16, headers: Vec<(String, String)>| MockResponse::Json {
        status,
        headers,
        body: json!({ "error": { "message": format!("refused key {KEY}") } }).to_string(),
    };
    let raw = |content_type: &str, body: String| MockResponse::Raw {
        status: 200,
        content_type: Some(content_type.to_owned()),
        headers: Vec::new(),
        body,
    };
    let sse = |header_delay, frame: String| MockResponse::SseStream {
        header_delay,
        frames: vec![SseFrame::immediate(frame)],
        tail_delay: Duration::ZERO,
    };
    let is_invalid: fn(&AiError) -> bool = |err| matches!(err, AiError::InvalidResponse { .. });
    let is_refused: fn(&AiError) -> bool =
        |err| matches!(err, AiError::Authentication { status: 401, .. });

    type Case = (&'static str, MockResponse, fn(&AiError) -> bool);
    let cases: Vec<Case> = vec![
        ("401", echoed(401, Vec::new()), is_refused),
        (
            "429 with a delay",
            echoed(429, vec![("Retry-After".to_owned(), "42".to_owned())]),
            |err| {
                matches!(
                    err,
                    AiError::RateLimited {
                        retry_after_secs: Some(42),
                        ..
                    }
                )
            },
        ),
        (
            "a redirect is not followed",
            echoed(
                302,
                vec![(
                    "Location".to_owned(),
                    "http://10.0.0.99/steal-credentials".to_owned(),
                )],
            ),
            |err| matches!(err, AiError::Provider { status: 302, .. }),
        ),
        ("500", echoed(500, Vec::new()), |err| {
            matches!(err, AiError::Provider { status: 500, .. })
        }),
        (
            "a login page",
            raw("text/html", format!("<html>login failed for {KEY}</html>")),
            is_invalid,
        ),
        (
            "malformed JSON",
            raw("application/json", "{not-json".to_owned()),
            is_invalid,
        ),
        (
            "an empty reply",
            raw("text/plain", String::new()),
            is_invalid,
        ),
        (
            "a malformed event",
            sse(Duration::ZERO, "data: {not-valid-json\n\n".to_owned()),
            is_invalid,
        ),
        (
            "a dropped connection",
            MockResponse::DropConnection,
            |err| matches!(err, AiError::Network { .. }),
        ),
        (
            "headers that never arrive",
            sse(Duration::from_millis(1_500), "data: [DONE]\n\n".to_owned()),
            |err| matches!(err, AiError::Timeout),
        ),
    ];

    let client = AiClient::with_timeouts(AiTimeouts {
        connect: Duration::from_secs(2),
        response_headers: Duration::from_millis(500),
        idle_read: Duration::from_millis(500),
    });
    let key = SecretString::new(KEY);
    let mut failures = Vec::new();
    for (name, reply, expected) in cases {
        // Each case has its own server, so a late reply cannot answer the next one.
        let server = MockAiServer::start();
        server.enqueue(reply);
        let result = client.stream_chat(
            &openai_provider(server.base_url("v1")),
            Some(&key),
            &ChatRequest::new("test"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        );
        match result {
            Err(err) if expected(&err) && !format!("{err} {err:?}").contains(KEY) => {}
            other => failures.push(format!("{name}: {other:?}")),
        }
        let sent = server.recorded_requests();
        let authorization = sent
            .first()
            .and_then(|req| req.headers.get("authorization"));
        if name != "a dropped connection" && authorization != Some(&format!("Bearer {KEY}")) {
            failures.push(format!("{name}: sent {authorization:?}"));
        }
    }

    // Anthropic reports a refused key inside a successful stream.
    let server = MockAiServer::start();
    server.enqueue(sse(
        Duration::ZERO,
        format!(
            "event: error\ndata: {}\n\n",
            json!({ "type": "error", "error": {
                "type": "authentication_error", "message": format!("Invalid x-api-key {KEY}")
            } })
        ),
    ));
    match client.test_connection(
        &anthropic_provider(server.base_url("")),
        Some(&key),
        &AtomicBool::new(false),
    ) {
        Err(err) if is_refused(&err) && !format!("{err} {err:?}").contains(KEY) => {}
        other => failures.push(format!("an error inside a stream: {other:?}")),
    }
    let sent = &server.recorded_requests()[0];
    assert_eq!(sent.headers.get("x-api-key").map(String::as_str), Some(KEY));
    assert!(!sent.headers.contains_key("authorization"));
    assert!(failures.is_empty(), "{failures:#?}");
}
