//! Fork: OpenAI reasoning items bound to their model (specs/fork-rust-responses-reasoning-replay.md rules 6 and 10).

use rust_cli_kernel_api::message::{ContentBlock, OpenAiReasoning, ReasoningOrigin};
use rust_cli_kernel_api::model::{ApiContent, ApiMessage, ApiRole, ModelSelection};

use super::*;

fn reasoning(origin: Option<(&str, &str)>) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: "plan".to_owned(),
        signature: None,
        openai: Some(Box::new(OpenAiReasoning {
            item_id: "rs_1".to_owned(),
            encrypted_content: Some("gAAA".to_owned()),
            origin: origin.map(|(provider, model)| ReasoningOrigin {
                provider: provider.to_owned(),
                model: model.to_owned(),
            }),
        })),
    }
}

fn item(block: &ContentBlock) -> Option<&OpenAiReasoning> {
    match block {
        ContentBlock::Thinking { openai, .. } => openai.as_deref(),
        _ => None,
    }
}

fn assistant(blocks: Vec<ContentBlock>) -> ApiMessage {
    ApiMessage {
        role: ApiRole::Assistant,
        content: blocks
            .into_iter()
            .map(|block| ApiContent {
                block,
                cache_control: None,
                meta: false,
            })
            .collect(),
        output_config: None,
    }
}

#[test]
fn a_new_reply_binds_its_items_to_the_request_model() {
    let mut content = vec![reasoning(None), ContentBlock::Text { text: "x".into() }];
    bind(&mut content, &ModelSelection::new("chatgpt", "gpt-6"));
    assert_eq!(
        item(&content[0]).and_then(|item| item.origin.clone()),
        Some(ReasoningOrigin {
            provider: "chatgpt".to_owned(),
            model: "gpt-6".to_owned(),
        })
    );
}

#[test]
fn items_of_another_model_or_provider_lose_the_ciphertext_and_keep_the_text() {
    let mut messages = vec![assistant(vec![
        reasoning(Some(("chatgpt", "gpt-6"))),
        reasoning(Some(("chatgpt", "gpt-5.5"))),
        reasoning(Some(("openai", "gpt-6"))),
        reasoning(None),
    ])];
    unbind_foreign(&mut messages, &ModelSelection::new("chatgpt", "gpt-6"));
    let kept: Vec<bool> = messages[0]
        .content
        .iter()
        .map(|content| item(&content.block).is_some())
        .collect();
    assert_eq!(kept, vec![true, false, false, true]);
    assert!(messages[0].content.iter().all(|content| matches!(
        &content.block,
        ContentBlock::Thinking { thinking, .. } if thinking == "plan"
    )));
}
