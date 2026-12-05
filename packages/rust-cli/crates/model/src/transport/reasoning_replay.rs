//! Fork: repair of a rejected OpenAI Responses reasoning replay (specs/fork-rust-responses-reasoning-replay.md rules 12
//! and 13). A ciphertext the server can no longer verify (another organization's key, a gateway routing to another
//! account, an expired item) fails every later request that replays it, so the request is resent once without the
//! reasoning items and their ids are left out of later requests.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use rust_cli_kernel_api::message::ContentBlock;
use rust_cli_kernel_api::model::ApiMessage;
use serde_json::Value;

/// Node `OPENAI_INVALID_ENCRYPTED_CONTENT_CODE`.
const INVALID_ENCRYPTED_CONTENT: &str = "invalid_encrypted_content";
/// Node `ENCRYPTED_CONTENT_NAMES`: gateways without the code name the field in their message.
const NAMES: [&str; 2] = ["encrypted content", "encrypted_content"];
/// Node `ENCRYPTED_CONTENT_REJECTION_PHRASES`: the two confirmed rejection texts.
const PHRASES: [&str; 2] = ["could not be verified", "has expired"];

/// Node `isOpenAiEncryptedReasoningRejection`: a 400 with the code, or an error message naming the ciphertext and one of
/// the confirmed rejection phrases.
pub(super) fn rejected(status: u16, body: &str) -> bool {
    if status != 400 {
        return false;
    }
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let code = value
        .pointer("/error/code")
        .or_else(|| value.get("code"))
        .and_then(Value::as_str);
    if code == Some(INVALID_ENCRYPTED_CONTENT) {
        return true;
    }
    // The error message only, as Node: a gateway that echoes the request input in its error body would name the
    // ciphertext field without rejecting it. A body that is not JSON is the message itself.
    let message = match value
        .pointer("/error/message")
        .or_else(|| value.get("message"))
    {
        Some(message) => message.as_str().unwrap_or_default().to_lowercase(),
        None if value.is_null() => body.to_lowercase(),
        None => return false,
    };
    NAMES.iter().any(|name| message.contains(name))
        && PHRASES.iter().any(|phrase| message.contains(phrase))
}

/// The encoded Responses body without its `reasoning` input items, and the removed item ids. None when the body has no
/// reasoning item (nothing to repair: the rejection is returned as it is).
pub(super) fn strip(body: &[u8]) -> Option<(Vec<u8>, Vec<String>)> {
    let mut value: Value = serde_json::from_slice(body).ok()?;
    let input = value.get_mut("input")?.as_array_mut()?;
    let before = input.len();
    let mut ids = Vec::new();
    input.retain(|item| {
        if item.get("type").and_then(Value::as_str) != Some("reasoning") {
            return true;
        }
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            ids.push(id.to_owned());
        }
        false
    });
    if input.len() == before {
        return None;
    }
    Some((serde_json::to_vec(&value).ok()?, ids))
}

/// Reasoning item ids the server rejected, for the life of the model client (rule 13). Clones share one set.
#[derive(Clone, Default)]
pub(crate) struct RejectedReasoning(Arc<Mutex<HashSet<String>>>);

impl RejectedReasoning {
    pub(super) fn remember(&self, ids: Vec<String>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(ids);
    }

    /// Drops the item of every thinking block whose id was rejected before; the thinking text stays.
    pub(super) fn leave_out(&self, messages: &mut [ApiMessage]) {
        let rejected = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if rejected.is_empty() {
            return;
        }
        for content in messages.iter_mut().flat_map(|message| &mut message.content) {
            if let ContentBlock::Thinking { openai, .. } = &mut content.block
                && openai
                    .as_ref()
                    .is_some_and(|item| rejected.contains(&item.item_id))
            {
                *openai = None;
            }
        }
    }
}

#[cfg(test)]
#[path = "reasoning_replay_tests.rs"]
mod tests;
