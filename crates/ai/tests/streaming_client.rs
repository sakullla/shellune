//! External integration smoke test verifying the `test-support` mock server
//! and public `shellune-ai` streaming API across the crate boundary.
#![cfg(feature = "test-support")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::json;
use shellune_ai::testing::{MockAiServer, MockResponse, SseFrame};
use shellune_ai::{
    AiClient, AiReasoningEffort, AiTokenUsage, AiToolCall, AiToolSpec, ChatMessage, ChatRequest,
    FinishReason, StreamEvent,
};
use shellune_core::{AiProtocol, AiProviderConfig, SecretString};

#[test]
fn test_support_mock_server_drives_public_streaming_api_for_all_protocols() {
    let server = MockAiServer::start();
    let client = AiClient::new();

    server.enqueue(MockResponse::openai_sse("gpt-4.1", &["Hello ", "world"]));
    let openai = AiProviderConfig::new(
        "OpenAI",
        AiProtocol::OpenAiCompatible,
        server.base_url("v1"),
        "gpt-4.1",
        false,
        true,
    )
    .expect("valid");
    let mut chunks = Vec::new();
    let res = client
        .stream_chat(
            &openai,
            Some(&SecretString::new("sk-integration-test")),
            &ChatRequest::new("Say hello"),
            Arc::new(AtomicBool::new(false)),
            |event| {
                if let StreamEvent::TextDelta(delta) = event {
                    chunks.push(delta);
                }
            },
        )
        .expect("openai ok");
    assert_eq!(chunks, vec!["Hello ", "world"]);
    assert_eq!(res.content, "Hello world");
    assert_eq!(res.finish_reason, Some(FinishReason::Stop));

    server.enqueue(MockResponse::anthropic_sse(
        "claude-sonnet-4-20250514",
        &["Anthropic ", "stream"],
    ));
    let anthropic = AiProviderConfig::new(
        "Anthropic",
        AiProtocol::Anthropic,
        server.base_url("v1"),
        "claude-sonnet-4-20250514",
        false,
        true,
    )
    .expect("valid");
    let res = client
        .stream_chat(
            &anthropic,
            Some(&SecretString::new("sk-ant-integration-test")),
            &ChatRequest::new("Say hello"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("anthropic ok");
    assert_eq!(res.content, "Anthropic stream");
    assert_eq!(res.finish_reason, Some(FinishReason::Stop));

    server.enqueue(MockResponse::openai_responses_sse(
        "gpt-4.1",
        &["Responses ", "stream"],
    ));
    let responses = AiProviderConfig::new(
        "OpenAI Responses",
        AiProtocol::OpenAiResponses,
        server.base_url("v1"),
        "gpt-4.1",
        false,
        false,
    )
    .expect("valid");
    let res = client
        .stream_chat(
            &responses,
            None,
            &ChatRequest::new("Say hello"),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("responses ok");
    assert_eq!(res.content, "Responses stream");
    assert_eq!(res.finish_reason, Some(FinishReason::Stop));

    // Connection probe across all three protocols via the public crate boundary.
    let cancel = AtomicBool::new(false);
    server.enqueue(MockResponse::openai_sse("gpt-4.1", &["ok"]));
    let _openai_ms = client
        .test_connection(
            &openai,
            Some(&SecretString::new("sk-integration-test")),
            &cancel,
        )
        .expect("openai test_connection ok");

    server.enqueue(MockResponse::anthropic_sse(
        "claude-sonnet-4-20250514",
        &["ok"],
    ));
    let _anthropic_ms = client
        .test_connection(
            &anthropic,
            Some(&SecretString::new("sk-ant-integration-test")),
            &cancel,
        )
        .expect("anthropic test_connection ok");

    server.enqueue(MockResponse::openai_responses_sse("gpt-4.1", &["ok"]));
    let _responses_ms = client
        .test_connection(&responses, None, &cancel)
        .expect("responses test_connection ok");
}

#[test]
fn public_api_supports_tools_usage_model_override_and_pure_chat_isolation_across_all_protocols() {
    let server = MockAiServer::start();
    let client = AiClient::new();
    let tool = AiToolSpec::new(
        "list_sessions",
        "List open terminal sessions.",
        json!({ "type": "object", "properties": {} }),
    );

    // 1. OpenAI Compatible: model_override + reasoning_effort + tools + SSE tool_calls + usage
    let openai = AiProviderConfig::new(
        "OpenAI",
        AiProtocol::OpenAiCompatible,
        server.base_url("v1"),
        "gpt-4.1-mini",
        false,
        false,
    )
    .expect("valid");
    server.enqueue(MockResponse::SseStream {
        header_delay: Duration::ZERO,
        frames: vec![
            SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "model": "o3-mini",
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "list_sessions", "arguments": "{}" }
                            }]
                        },
                        "finish_reason": null
                    }]
                })
            )),
            SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "model": "o3-mini",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]
                })
            )),
            SseFrame::immediate(format!(
                "data: {}\n\n",
                json!({
                    "model": "o3-mini",
                    "choices": [],
                    "usage": { "prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18 }
                })
            )),
            SseFrame::immediate("data: [DONE]\n\n"),
        ],
        tail_delay: Duration::ZERO,
    });
    let mut saw_tool_delta = false;
    let res = client
        .stream_chat(
            &openai,
            None,
            &ChatRequest::new("Which sessions are open?")
                .with_model_override("o3-mini")
                .with_reasoning_effort(AiReasoningEffort::Medium)
                .with_tools(vec![tool.clone()]),
            Arc::new(AtomicBool::new(false)),
            |ev| {
                if matches!(ev, StreamEvent::ToolCallDelta { .. }) {
                    saw_tool_delta = true;
                }
            },
        )
        .expect("openai tool call");
    assert!(saw_tool_delta);
    assert_eq!(res.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(
        res.tool_calls,
        vec![AiToolCall::new("call_1", "list_sessions", "{}")]
    );
    assert_eq!(
        res.usage,
        Some(AiTokenUsage {
            input_tokens: 11,
            output_tokens: 7,
            total_tokens: 18,
        })
    );

    // 2. OpenAI Responses: tool-call-only turn + follow-up with tool_result and empty prompt
    let responses = AiProviderConfig::new(
        "Responses",
        AiProtocol::OpenAiResponses,
        server.base_url("v1"),
        "gpt-4.1",
        false,
        false,
    )
    .expect("valid");
    server.enqueue(MockResponse::Json {
        status: 200,
        headers: Vec::new(),
        body: json!({
            "status": "completed",
            "model": "o4-mini",
            "output": [
                { "type": "reasoning", "summary": [{ "type": "summary_text", "text": "Checking sessions." }] },
                { "type": "function_call", "call_id": "call_r1", "name": "list_sessions", "arguments": "{}" }
            ],
            "usage": { "input_tokens": 22, "output_tokens": 9, "total_tokens": 31 }
        })
        .to_string(),
    });
    let r1 = client
        .stream_chat(
            &responses,
            None,
            &ChatRequest::new("List open sessions")
                .with_model_override("o4-mini")
                .with_reasoning_effort(AiReasoningEffort::Low)
                .with_tools(vec![tool.clone()]),
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("responses tool turn");
    assert_eq!(r1.thinking, "Checking sessions.");
    assert_eq!(r1.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(r1.tool_calls.len(), 1);

    // 3. Anthropic: Pure Chat omits tools and mcp_servers; Assistant mode sends tool_result history
    let anthropic = AiProviderConfig::new(
        "Anthropic",
        AiProtocol::Anthropic,
        server.base_url(""),
        "claude-sonnet-4-20250514",
        false,
        false,
    )
    .expect("valid");
    let pure_payload =
        AiClient::build_payload(&anthropic, &ChatRequest::new("Just chat")).expect("pure");
    assert!(pure_payload.get("tools").is_none());
    assert!(pure_payload.get("mcp_servers").is_none());

    server.enqueue(MockResponse::anthropic_sse(
        "claude-sonnet-4-20250514",
        &["You have 1 open session."],
    ));
    let followup = ChatRequest::new("")
        .with_history(vec![
            ChatMessage::user("List open sessions"),
            ChatMessage::assistant_with_tool_calls(
                "",
                vec![AiToolCall::new("toolu_1", "list_sessions", "{}")],
            ),
            ChatMessage::tool_result(
                "toolu_1",
                Some("list_sessions".to_owned()),
                r#"{"sessions":["local-1"]}"#,
                false,
            ),
        ])
        .with_tools(vec![tool]);
    let r2 = client
        .stream_chat(
            &anthropic,
            None,
            &followup,
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .expect("anthropic tool followup");
    assert_eq!(r2.content, "You have 1 open session.");
    assert_eq!(r2.finish_reason, Some(FinishReason::Stop));

    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].json.as_ref().expect("json")["model"], "o3-mini");
    assert_eq!(recorded[1].json.as_ref().expect("json")["model"], "o4-mini");
    assert_eq!(
        recorded[2].json.as_ref().expect("json")["messages"][2]["content"][0]["type"],
        "tool_result"
    );
}
