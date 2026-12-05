//! Fork: OpenAI Responses reasoning items replayed into `input`
//! (specs/fork-rust-responses-reasoning-replay.md rules 7 to 9).

use rust_cli_base::models;
use rust_cli_kernel_api::ids::ToolUseId;
use rust_cli_kernel_api::message::{ContentBlock, OpenAiReasoning};
use rust_cli_kernel_api::model::ApiRole;
use serde_json::{Value, json};

use super::*;
use crate::openai::lower::tests::{message, text};
use crate::wire::tests::request;

fn reasoning(thinking: &str, item_id: &str, ciphertext: Option<&str>) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: thinking.to_owned(),
        signature: None,
        openai: Some(Box::new(OpenAiReasoning {
            item_id: item_id.to_owned(),
            encrypted_content: ciphertext.map(str::to_owned),
            origin: None,
        })),
    }
}

fn call(id: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: ToolUseId::new(id),
        name: "Read".to_owned(),
        input: json!({}),
    }
}

/// The `input` items of a Responses body for one user turn and one assistant reply.
fn input(reply: Vec<ContentBlock>) -> Vec<Value> {
    let request = request(vec![
        message(ApiRole::User, vec![text("hi")]),
        message(ApiRole::Assistant, reply),
    ]);
    let body: Value = serde_json::from_str(&body(models::GPT_5_4, request, &[]).unwrap()).unwrap();
    body["input"].as_array().unwrap()[1..].to_vec()
}

#[test]
fn a_reasoning_item_is_replayed_before_its_output_in_the_ai_sdk_shape() {
    let request = request(vec![
        message(ApiRole::User, vec![text("hi")]),
        message(
            ApiRole::Assistant,
            vec![
                reasoning("plan", "rs_1", Some("gAAA")),
                text("Looking."),
                call("call_1"),
            ],
        ),
    ]);
    let body = body(models::GPT_5_4, request, &[]).unwrap();
    assert!(
        body.contains(concat!(
            r#"{"type":"reasoning","id":"rs_1","encrypted_content":"gAAA","summary":[{"type":"summary_text","text":"plan"}]},"#,
            r#"{"role":"assistant","content":[{"type":"output_text","text":"Looking."}]},"#,
            r#"{"type":"function_call","call_id":"call_1","name":"Read","arguments":"{}"}"#,
        )),
        "{body}"
    );
}

#[test]
fn segments_of_one_item_merge_and_items_without_ciphertext_are_not_sent() {
    let items = input(vec![
        reasoning("first", "rs_1", None),
        reasoning("", "rs_2", None),
        reasoning("second", "rs_1", Some("gAAA")),
        reasoning("", "rs_3", Some("gCCC")),
        call("call_1"),
    ]);
    assert_eq!(
        items,
        vec![
            json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "gAAA", "summary": [
                {"type": "summary_text", "text": "first"}, {"type": "summary_text", "text": "second"}]}),
            json!({"type": "reasoning", "id": "rs_3", "encrypted_content": "gCCC", "summary": []}),
            json!({"type": "function_call", "call_id": "call_1", "name": "Read", "arguments": "{}"}),
        ]
    );
}

#[test]
fn reasoning_with_no_following_output_is_dropped() {
    // Reasoning after the last text or call (a reply that stopped after reasoning) has no following item; Responses
    // rejects it with a 400.
    let items = input(vec![
        reasoning("", "rs_1", Some("gAAA")),
        text("Done."),
        reasoning("", "rs_2", Some("gBBB")),
    ]);
    assert_eq!(
        items,
        vec![
            json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "gAAA", "summary": []}),
            json!({"role": "assistant", "content": [{"type": "output_text", "text": "Done."}]}),
        ]
    );
    assert_eq!(
        input(vec![reasoning("", "rs_1", Some("gAAA"))]),
        Vec::<Value>::new()
    );
}

#[test]
fn thinking_without_an_item_and_empty_ciphertext_are_not_replayed() {
    let signed = ContentBlock::Thinking {
        thinking: "anthropic".to_owned(),
        signature: Some("sig".to_owned()),
        openai: None,
    };
    let items = input(vec![signed, reasoning("", "rs_1", Some("")), text("Done.")]);
    assert_eq!(
        items,
        vec![json!({"role": "assistant", "content": [{"type": "output_text", "text": "Done."}]})]
    );
}

#[test]
fn chat_completions_keep_only_the_reasoning_text() {
    let request = request(vec![
        message(ApiRole::User, vec![text("hi")]),
        message(
            ApiRole::Assistant,
            vec![reasoning("plan", "rs_1", Some("gAAA")), text("Done.")],
        ),
    ]);
    let body = crate::openai::chat::body("m", request, &[]).unwrap();
    assert!(
        body.contains(r#"{"role":"assistant","content":"Done.","reasoning_content":"plan"}"#),
        "{body}"
    );
    assert!(!body.contains("gAAA"), "{body}");
}
