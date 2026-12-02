//! Fork: an OpenAI Responses reasoning item is bound to the provider and model that produced it; its ciphertext is only
//! replayed to that same pair (specs/fork-rust-responses-reasoning-replay.md rules 6 and 10, Node
//! `removeCrossModelReasoning` for OpenAI ciphertext).

use rust_cli_kernel_api::message::{ContentBlock, ReasoningOrigin};
use rust_cli_kernel_api::model::{ApiMessage, ModelSelection};

/// Binds the reasoning items of a new reply to the request's selection.
pub(crate) fn bind(content: &mut [ContentBlock], selection: &ModelSelection) {
    for block in content {
        if let ContentBlock::Thinking {
            openai: Some(item), ..
        } = block
        {
            item.origin = Some(ReasoningOrigin {
                provider: selection.provider.clone(),
                model: selection.model.clone(),
            });
        }
    }
}

/// Drops the item of every thinking block bound to another provider or model; the text stays. A block without an
/// origin is kept, as Node keeps the reasoning of a message without provider or model ids.
pub(crate) fn unbind_foreign(messages: &mut [ApiMessage], selection: &ModelSelection) {
    for content in messages.iter_mut().flat_map(|message| &mut message.content) {
        if let ContentBlock::Thinking { openai, .. } = &mut content.block
            && openai
                .as_ref()
                .and_then(|item| item.origin.as_ref())
                .is_some_and(|origin| {
                    origin.provider != selection.provider || origin.model != selection.model
                })
        {
            *openai = None;
        }
    }
}

#[cfg(test)]
#[path = "reasoning_origin_tests.rs"]
mod tests;
