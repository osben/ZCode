//! Fork: OpenAI Responses reasoning items ↔ Node reasoning parts with `metadata.openai`
//! (specs/fork-rust-responses-reasoning-replay.md rule 2).
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::message::{ContentBlock, Message, OpenAiReasoning, ReasoningOrigin};
use rust_cli_kernel_api::store::SessionStore;
use serde_json::{Value, json};

use crate::tests::{TestStore, assistant, batch, started, text, user};

fn sid() -> SessionId {
    SessionId::new("sess_1")
}

fn reasoning(thinking: &str, item_id: &str, ciphertext: Option<&str>) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: thinking.into(),
        signature: None,
        openai: Some(Box::new(OpenAiReasoning {
            item_id: item_id.into(),
            encrypted_content: ciphertext.map(str::to_owned),
            origin: None,
        })),
    }
}

fn reasoning_parts(t: &TestStore, message: &str) -> Vec<Value> {
    t.rows(&format!(
        "select data from part where message_id = '{message}' and data like '{{\"type\":\"reasoning\"%'
         order by sequence"
    ))
    .into_iter()
    .map(|row| serde_json::from_str(row[0].as_str().unwrap()).unwrap())
    .collect()
}

#[tokio::test]
async fn reasoning_items_are_stored_as_node_writes_them_and_read_back() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    let reply = assistant(
        "msg_rv_a1",
        vec![
            reasoning("", "rs_1", Some("gAAA")),
            reasoning("plan", "rs_2", None),
            text("Hi"),
        ],
        None,
    );
    let facts = vec![user("msg_ru_u1", "Hello"), reply];
    t.store.commit(&sid(), batch(None, facts)).await.unwrap();

    let metadata: Vec<(Value, Value)> = reasoning_parts(&t, "msg_rv_a1")
        .into_iter()
        .map(|part| (part["text"].clone(), part["metadata"].clone()))
        .collect();
    assert_eq!(
        metadata,
        vec![
            (
                json!(""),
                json!({"openai": {"itemId": "rs_1", "reasoningEncryptedContent": "gAAA"}})
            ),
            (
                json!("plan"),
                json!({"openai": {"itemId": "rs_2", "reasoningEncryptedContent": null}})
            ),
        ]
    );

    let loaded = t.store.load(&sid()).await.unwrap();
    let Some(Message::Assistant(assistant)) = loaded.messages.last() else {
        panic!("no assistant: {:?}", loaded.messages);
    };
    // Cold read takes the origin from the record's provider and model (rule 2).
    let origin = Some(ReasoningOrigin {
        provider: "p".into(),
        model: "m".into(),
    });
    let mut expected = [
        reasoning("", "rs_1", Some("gAAA")),
        reasoning("plan", "rs_2", None),
    ];
    for block in &mut expected {
        if let ContentBlock::Thinking {
            openai: Some(item), ..
        } = block
        {
            item.origin = origin.clone();
        }
    }
    assert_eq!(assistant.content[..2], expected);
}
