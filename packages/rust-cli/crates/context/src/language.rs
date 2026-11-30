//! Fork (desktop App): the `language` attachment, Node's reply language reminder
//! (specs/fork-rust-reply-language.md; Node `context-refresh.ts`: `buildRuntimeContextAnnouncements`,
//! `restateContextAfterCompact`).
//!
//! The Host's setting is read once per collection of the main thread's input attachments ([`ReplyLanguageSource`]); what the
//! model was told is only in the history, so a resume needs no state.

use std::sync::Arc;

use rust_cli_base::reminder::unwrap;
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::model::QuerySource;
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::reply_language::{CLEARED, ReplyLanguageSource, SOURCE, body};
use serde_json::Value;

use crate::PromptAssembler;
use crate::render::{attachments, since_boundary};

/// What one read of the Host's setting gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The read failed or was not made: nothing is known, nothing changes.
    Unknown,
    /// The Host has no setting.
    Unset,
    /// The Host's (trimmed) setting.
    Set(String),
}

/// The text of the last `language` attachment of `history`, unwrapped (Node compares the content, not the metadata).
fn last_announced(history: &[Message]) -> Option<&str> {
    attachments(history, SOURCE)
        .next_back()
        .map(|attachment| unwrap(&attachment.text))
}

/// Node `buildRuntimeContextAnnouncements`, the language part: the reminder this reading adds to `history` (the part after
/// the last compaction boundary). A language is announced when it differs from the last announcement; no setting announces
/// the clear text once, and only after some announcement; an unknown reading changes nothing (a failed read is temporary,
/// so it is not a clear, or the next good read of the same value would announce it again).
pub(crate) fn announce(history: &[Message], reading: &Reading) -> Option<(String, Value)> {
    let previous = last_announced(history);
    let text = match reading {
        Reading::Set(language) => body(language),
        Reading::Unset if previous.is_some() => CLEARED.to_owned(),
        Reading::Unset | Reading::Unknown => return None,
    };
    (previous != Some(text.as_str())).then_some((text, Value::Null))
}

/// Node `restateContextAfterCompact`, the language part: the latest announcement of `pre_compact`, unless the kept segment
/// has one (whatever it says) or the latest is the clear text.
pub(crate) fn restate(pre_compact: &[Message], kept: &[Message]) -> Option<(String, Value)> {
    let latest = last_announced(since_boundary(pre_compact))?;
    (attachments(kept, SOURCE).next().is_none() && latest != CLEARED)
        .then(|| (latest.to_owned(), Value::Null))
}

impl PromptAssembler {
    /// Fork: attach the reader of the Host's reply language (the desktop app-server only).
    #[must_use]
    pub fn with_reply_language(mut self, source: Arc<dyn ReplyLanguageSource>) -> Self {
        self.reply_language = Some(source);
        self
    }

    /// One read of the Host's setting for a main thread request (Node `readCurrentReplyLanguage`); [`Reading::Unknown`]
    /// without a reader, for any other source, and for a failed read (logged at debug: it happens as often as the message
    /// flow).
    pub(crate) async fn read_reply_language(&self, request: &ContextRequest) -> Reading {
        let Some(source) = &self.reply_language else {
            return Reading::Unknown;
        };
        if !matches!(request.source, QuerySource::MainThread) {
            return Reading::Unknown;
        }
        match source.read(&request.session).await {
            Ok(Some(language)) => Reading::Set(language),
            Ok(None) => Reading::Unset,
            Err(error) => {
                tracing::debug!(event = "reply_language.read_skipped", %error, "reply language read skipped");
                Reading::Unknown
            }
        }
    }
}
