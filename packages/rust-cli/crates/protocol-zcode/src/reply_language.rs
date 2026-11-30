//! Fork (desktop App): the Host's agent reply language over `session/readReplyLanguage`
//! (specs/fork-rust-reply-language.md, rules L4 and L5; Node `createReplyLanguageReader`).
//!
//! One reverse request per read, never cached: the Host answers from memory and the kernel asks on every collection of the
//! main thread's input attachments. It shares the channel of the other Host preference reads
//! ([`crate::subagent_config::ask_host`]: the wait for the attach acknowledgement and the answer under one bound) and has
//! its own short bound, `ZCODE_REPLY_LANGUAGE_REQUEST_TIMEOUT_MS`.
//!
//! The reply is checked by hand, not by the generated inbound schema: zod trims the string before it measures it and counts
//! code points, which a JSON Schema cannot say (`minLength` and `maxLength` would see the untrimmed text).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rust_cli_base::js::string::trim;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::reply_language::ReplyLanguageSource;
use serde_json::{Value, json};

use crate::context::Context;
use crate::subagent_config::ask_host;

pub const READ: &str = "session/readReplyLanguage";
/// Node `ZCODE_REPLY_LANGUAGE_REQUEST_TIMEOUT_MS`.
const LIMIT: Duration = Duration::from_millis(2_000);
/// Node `REPLY_LANGUAGE_MAX_LENGTH`.
const MAX_LENGTH: usize = 256;

/// Reads the setting through the Host (desktop app-server).
pub struct HostReplyLanguage {
    context: Arc<Context>,
    limit: Duration,
}

impl HostReplyLanguage {
    pub fn new(context: Arc<Context>) -> Self {
        Self::with_limit(context, LIMIT)
    }

    pub(crate) fn with_limit(context: Arc<Context>, limit: Duration) -> Self {
        Self { context, limit }
    }
}

/// Node's `zcodeSessionReadReplyLanguageResultSchema`: `{ language: string | null }`, strict; a string is trimmed (zod
/// `.trim()`), then must hold 1 to 256 code points. `Ok(None)` is "not set".
pub(crate) fn parse_reply(reply: &Value) -> Result<Option<String>, String> {
    let object = reply
        .as_object()
        .ok_or_else(|| "the reply is not an object".to_owned())?;
    if object.len() != 1 {
        return Err("the reply must hold `language` and nothing else".to_owned());
    }
    match object.get("language") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let language = trim(text);
            match language.chars().count() {
                0 => Err("the language is blank".to_owned()),
                length if length > MAX_LENGTH => Err(format!(
                    "the language is longer than {MAX_LENGTH} characters"
                )),
                _ => Ok(Some(language.to_owned())),
            }
        }
        Some(_) => Err("`language` is neither a string nor null".to_owned()),
        None => Err("the reply has no `language`".to_owned()),
    }
}

#[async_trait]
impl ReplyLanguageSource for HostReplyLanguage {
    async fn read(&self, session: &SessionId) -> Result<Option<String>, String> {
        let params = json!({ "sessionId": session.as_str() });
        // Every failure is a failure: a Host that does not know the method (-32601) is no different from one that
        // timed out, and neither is "not set" (Node's reader throws, core skips the announcement).
        let reply = ask_host(&self.context, self.limit, READ, &params)
            .await?
            .map_err(|(code, message)| {
                format!("{READ} failed (JSON-RPC error {code}: {message})")
            })?;
        parse_reply(&reply).map_err(|error| format!("invalid {READ} reply: {error}"))
    }
}

#[cfg(test)]
#[path = "reply_language_tests.rs"]
mod tests;
