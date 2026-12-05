//! OpenAI Chat / Responses 经本地 HTTP 夹具的端到端：URL、鉴权 header、Provider header 与补丁、
//! SSE 任意切分后的事件，以及错误分类。

#![allow(
    clippy::unwrap_used,
    reason = "辅助函数与替身不在 #[test] 函数里，clippy 的测试放行不覆盖它；失败即测试失败"
)]

use rust_cli_base::models;
use std::sync::Arc;

use rust_cli_base::secret::RedactedString;
use rust_cli_kernel_api::message::{ContentBlock, StopReason};
use rust_cli_kernel_api::model::{ModelError, ModelEvent, QuerySource, ToolDefinition};
use rust_cli_kernel_api::provider::{Credential, ModelCapabilities, ModelEndpoint, WireProtocol};
use rust_cli_model::{FixedEndpoint, ProviderModel, RouteOptions};
use rust_cli_net::{Egress, NetworkPolicy};
use serde_json::json;

use super::common::{assemble, clock, collect, fast_retry, request};
use super::fixture::{Fixture, Reply};

const KEY: &str = "sk-openai-test-0123456789";

fn endpoint(protocol: WireProtocol, base_url: String) -> ModelEndpoint {
    ModelEndpoint {
        protocol,
        base_url,
        model: String::new(),
        credential: Credential::ApiKey(RedactedString::new(KEY)),
        headers: vec![("X-Provider".to_owned(), RedactedString::new("p1"))],
        body_patches: vec![json!({"reasoning_effort": "high"})],
        capabilities: ModelCapabilities {
            supports_image: true,
            ..ModelCapabilities::default()
        },
        renewable: false,
        compress_body_over: None,
        anthropic_beta_query: true,
    }
}

async fn model(endpoint: ModelEndpoint) -> ProviderModel {
    let egress = Arc::new(Egress::new(NetworkPolicy::default()).await.unwrap());
    ProviderModel::new(
        egress,
        Arc::new(FixedEndpoint::new(endpoint)),
        clock(),
        RouteOptions {
            retry: fast_retry(2),
            ..RouteOptions::default()
        },
    )
}

/// 每个事件一行 `data:`，再把整段切成 7 字节的块（任意切分）。
fn sse(events: &[serde_json::Value], done: bool) -> Reply {
    let mut text: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    if done {
        text.push_str("data: [DONE]\n\n");
    }
    let mut reply = Reply::new(200).header("content-type", "text/event-stream");
    for chunk in text.as_bytes().chunks(7) {
        reply = reply.send(chunk.to_vec());
    }
    reply
}

fn read_tool() -> ToolDefinition {
    ToolDefinition {
        contract: Default::default(),
        name: "Read".to_owned(),
        description: "Read".to_owned(),
        input_schema: json!({"type": "object"}),
        cache_control: None,
    }
}

#[tokio::test]
async fn chat_completions_stream_text_and_tool_calls() {
    let reply = sse(
        &[
            json!({"id": "c1", "model": models::GLM_5, "choices": [{"delta": {"reasoning_content": "hm"}}]}),
            json!({"choices": [{"delta": {"content": "Reading."}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "Read", "arguments": "{\"file_path\":"}}]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "\"a.rs\"}"}}]}, "finish_reason": "tool_calls"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 4}}),
        ],
        true,
    );
    let server = Fixture::start(vec![reply]).await;
    let model = model(endpoint(
        WireProtocol::OpenAiChatCompletions,
        format!("{}/api/paas/v4/", server.url()),
    ))
    .await;
    let mut request = request("read a.rs", QuerySource::MainThread);
    request.tools = vec![read_tool()];
    let events = collect(&model, request).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        assemble(&events),
        vec![
            ContentBlock::Thinking {
                thinking: "hm".to_owned(),
                signature: None,
                openai: None,
            },
            ContentBlock::Text {
                text: "Reading.".to_owned(),
            },
            ContentBlock::ToolUse {
                id: rust_cli_kernel_api::ids::ToolUseId::new("call_1"),
                name: "Read".to_owned(),
                input: json!({"file_path": "a.rs"}),
            },
        ]
    );
    assert!(events.contains(&Ok(ModelEvent::MessageStop)));
    let captured = &server.requests()[0];
    assert_eq!(captured.target, "/api/paas/v4/chat/completions");
    assert_eq!(
        captured.header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert_eq!(captured.header("x-provider"), Some("p1"));
    assert_eq!(captured.header("accept"), Some("text/event-stream"));
    assert_eq!(captured.header("x-api-key"), None);
    assert_eq!(captured.header("anthropic-beta"), None);
    assert_eq!(
        captured.body,
        concat!(
            r#"{"model":"<model>","messages":[{"role":"user","content":"read a.rs"}],"#,
            r#""tools":[{"type":"function","function":{"name":"Read","description":"Read","parameters":{"type":"object"}}}],"#,
            r#""tool_choice":"auto","stream":true,"stream_options":{"include_usage":true},"max_tokens":1024,"reasoning_effort":"high"}"#,
        )
        .replace("<model>", models::GLM_5_3)
    );
}

#[tokio::test]
async fn responses_stream_text_and_finish() {
    let reply = sse(
        &[
            json!({"type": "response.created", "response": {"id": "r1", "model": models::GPT_5_4}}),
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"id": "m1", "type": "message"}}),
            json!({"type": "response.output_text.delta", "output_index": 0, "item_id": "m1", "delta": "Hello"}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": {"id": "m1", "type": "message"}}),
            json!({"type": "response.completed", "response": {"usage": {"input_tokens": 5, "output_tokens": 1}}}),
        ],
        false,
    );
    let server = Fixture::start(vec![reply]).await;
    let model = model(endpoint(
        WireProtocol::OpenAiResponses,
        format!("{}/v1", server.url()),
    ))
    .await;
    let events = collect(&model, request("hi", QuerySource::MainThread)).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        assemble(&events),
        vec![ContentBlock::Text {
            text: "Hello".to_owned(),
        }]
    );
    assert!(events.iter().any(|event| matches!(
        event,
        Ok(ModelEvent::MessageDelta {
            stop_reason: Some(StopReason::EndTurn),
            ..
        })
    )));
    let captured = &server.requests()[0];
    assert_eq!(captured.target, "/v1/responses");
    assert!(
        captured.body.starts_with(&format!(
            r#"{{"model":"{}","stream":true,"store":false,"#,
            models::GLM_5_3
        )),
        "{}",
        captured.body
    );
    assert!(
        captured.body.ends_with(r#""reasoning_effort":"high"}"#),
        "{}",
        captured.body
    );
}

#[tokio::test]
async fn openai_errors_are_classified_and_retried() {
    let limited = Reply::new(429)
        .header("retry-after-ms", "1")
        .send(json!({"error": {"message": "slow", "type": "requests"}}).to_string());
    let too_long = Reply::new(400).send(
        json!({"error": {"message": "maximum context length exceeded", "code": "context_length_exceeded"}})
            .to_string(),
    );
    let server = Fixture::start(vec![limited, too_long]).await;
    let model = model(endpoint(WireProtocol::OpenAiChatCompletions, server.url())).await;
    let events = collect(&model, request("hi", QuerySource::MainThread)).await;
    assert!(
        matches!(events.as_slice(), [Err(ModelError::PromptTooLong { .. })]),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn a_chat_stream_without_done_is_a_protocol_error() {
    let reply = sse(
        &[json!({"choices": [{"delta": {"content": "x"}, "finish_reason": "stop"}]})],
        false,
    );
    let server = Fixture::start(vec![reply]).await;
    let model = model(endpoint(WireProtocol::OpenAiChatCompletions, server.url())).await;
    let events = collect(&model, request("hi", QuerySource::MainThread)).await;
    assert!(
        matches!(events.last(), Some(Err(ModelError::Protocol { .. }))),
        "{events:?}"
    );
}

/// 模型不支持图片（model.md §10.5）：发出的请求里图片换成 Node 的占位文字；支持时照常是 `image_url`。
#[tokio::test]
async fn text_only_models_get_image_placeholders() {
    use rust_cli_kernel_api::message::ImageSource;
    use rust_cli_kernel_api::model::ApiContent;

    let done = || {
        sse(
            &[json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]})],
            true,
        )
    };
    let server = Fixture::start(vec![done(), done()]).await;
    let mut request = request("what is this", QuerySource::MainThread);
    request.messages[0].content.push(ApiContent {
        block: ContentBlock::Image {
            source: ImageSource::Base64 {
                media_type: "image/png".to_owned(),
                data: "iVBORw0KGgo=".to_owned(),
            },
            name: None,
        },
        cache_control: None,
        meta: false,
    });
    for supports_image in [false, true] {
        let endpoint = ModelEndpoint {
            capabilities: ModelCapabilities {
                supports_image,
                ..ModelCapabilities::default()
            },
            ..endpoint(WireProtocol::OpenAiChatCompletions, server.url())
        };
        let events = collect(&model(endpoint).await, request.clone()).await;
        assert!(events.iter().all(Result::is_ok), "{events:?}");
    }
    let requests = server.requests();
    assert!(
        requests[0].body.contains(
            r#"{"type":"text","text":"[Attached image/png]\n[Media omitted from provider request because the selected model does not support image input.]"}"#
        ),
        "{}",
        requests[0].body
    );
    assert!(!requests[0].body.contains("image_url"));
    assert!(
        requests[1].body.contains(
            r#"{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgo="}}"#
        ),
        "{}",
        requests[1].body
    );
}

/// Fork (specs/fork-rust-responses-reasoning-replay.md): a reasoning item, then the text that follows it.
pub(super) fn reasoning_reply(item_id: &str, ciphertext: &str) -> Reply {
    sse(
        &[
            json!({"type": "response.created", "response": {"id": "r1", "model": models::GPT_5_4}}),
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"id": item_id, "type": "reasoning"}}),
            json!({"type": "response.reasoning_summary_text.delta", "output_index": 0, "item_id": item_id, "delta": "plan"}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": {"id": item_id, "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "plan"}], "encrypted_content": ciphertext}}),
            json!({"type": "response.output_item.added", "output_index": 1, "item": {"id": "m1", "type": "message"}}),
            json!({"type": "response.output_text.delta", "output_index": 1, "item_id": "m1", "delta": "Looking."}),
            json!({"type": "response.output_item.done", "output_index": 1, "item": {"id": "m1", "type": "message"}}),
            json!({"type": "response.completed", "response": {"usage": {"input_tokens": 5, "output_tokens": 1}}}),
        ],
        false,
    )
}

/// The first request, its reply as the assistant turn, then a new user turn.
pub(super) fn follow_up(reply: Vec<ContentBlock>) -> rust_cli_kernel_api::model::ModelRequest {
    use rust_cli_kernel_api::model::{ApiContent, ApiMessage, ApiRole};
    let message = |role, blocks: Vec<ContentBlock>| ApiMessage {
        role,
        content: blocks
            .into_iter()
            .map(|block| ApiContent {
                block,
                cache_control: None,
                meta: false,
            })
            .collect(),
        output_config: None,
    };
    let mut next = request("hi", QuerySource::MainThread);
    next.messages.push(message(ApiRole::Assistant, reply));
    next.messages.push(message(
        ApiRole::User,
        vec![ContentBlock::Text {
            text: "go on".to_owned(),
        }],
    ));
    next
}

pub(super) const REPLAYED: &str = concat!(
    r#"{"type":"reasoning","id":"rs_1","encrypted_content":"gAAA","summary":[{"type":"summary_text","text":"plan"}]},"#,
    r#"{"role":"assistant","content":[{"type":"output_text","text":"Looking."}]}"#,
);

#[tokio::test]
async fn responses_replay_the_reasoning_item_of_the_previous_reply() {
    let server = Fixture::start(vec![
        reasoning_reply("rs_1", "gAAA"),
        reasoning_reply("rs_2", "gBBB"),
    ])
    .await;
    let model = model(endpoint(
        WireProtocol::OpenAiResponses,
        format!("{}/v1", server.url()),
    ))
    .await;
    let first = collect(&model, request("hi", QuerySource::MainThread)).await;
    assert!(first.iter().all(Result::is_ok), "{first:?}");
    let reply = assemble(&first);
    let events = collect(&model, follow_up(reply)).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let requests = server.requests();
    assert!(
        !requests[0].body.contains(r#""type":"reasoning""#),
        "{}",
        requests[0].body
    );
    assert!(requests[1].body.contains(REPLAYED), "{}", requests[1].body);
}

#[tokio::test]
async fn a_rejected_ciphertext_is_resent_once_without_reasoning_and_left_out_later() {
    let rejected = || {
        Reply::new(400).send(
            json!({"error": {"message": "The encrypted content for item rs_1 could not be verified.",
                "type": "invalid_request_error", "code": "invalid_encrypted_content"}})
            .to_string(),
        )
    };
    let server = Fixture::start(vec![
        reasoning_reply("rs_1", "gAAA"),
        rejected(),
        reasoning_reply("rs_2", "gBBB"),
        reasoning_reply("rs_3", "gCCC"),
    ])
    .await;
    let model = model(endpoint(
        WireProtocol::OpenAiResponses,
        format!("{}/v1", server.url()),
    ))
    .await;
    let reply = assemble(&collect(&model, request("hi", QuerySource::MainThread)).await);
    let events = collect(&model, follow_up(reply.clone())).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[1].body.contains(REPLAYED), "{}", requests[1].body);
    assert!(
        !requests[2].body.contains(r#""type":"reasoning""#),
        "{}",
        requests[2].body
    );
    assert!(
        requests[2].body.contains(r#""text":"Looking.""#),
        "{}",
        requests[2].body
    );
    // The next request with the same history leaves the rejected item out before it is sent.
    let events = collect(&model, follow_up(reply)).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert!(!requests[3].body.contains("gAAA"), "{}", requests[3].body);
}

#[tokio::test]
async fn a_second_rejection_ends_the_request() {
    let rejected = || {
        Reply::new(400).send(
            json!({"error": {"message": "encrypted content has expired", "type": "invalid_request_error"}})
                .to_string(),
        )
    };
    let server = Fixture::start(vec![
        reasoning_reply("rs_1", "gAAA"),
        rejected(),
        rejected(),
    ])
    .await;
    let model = model(endpoint(
        WireProtocol::OpenAiResponses,
        format!("{}/v1", server.url()),
    ))
    .await;
    let reply = assemble(&collect(&model, request("hi", QuerySource::MainThread)).await);
    let events = collect(&model, follow_up(reply)).await;
    assert!(
        matches!(events.last(), Some(Err(error)) if matches!(error.peel(), ModelError::InvalidRequest { .. })),
        "{events:?}"
    );
    assert_eq!(server.requests().len(), 3);
}
