//! External integration smoke test verifying the `test-support` mock server
//! and public `shellune-ai` streaming API across the crate boundary.
#![cfg(feature = "test-support")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use shellune_ai::testing::{MockAiServer, MockResponse};
use shellune_ai::{AiClient, ChatRequest, FinishReason, StreamEvent};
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
