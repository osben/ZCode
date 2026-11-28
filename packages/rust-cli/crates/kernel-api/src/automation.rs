//! Fork: the desktop Host's automation store as seen from the agent (Node `automation-port.ts`;
//! specs/fork-rust-automations.md, slice 2). The Cron tools build each request's params; the port sends it for the
//! owner session's workspace and checks the Host's reply against the protocol schema.

use async_trait::async_trait;
use serde_json::Value;

use crate::ids::SessionId;

pub const CREATE: &str = "automation/create";
pub const UPDATE: &str = "automation/update";
pub const LIST: &str = "automation/list";
pub const DELETE: &str = "automation/delete";
pub const PAUSE: &str = "automation/pause";
pub const CHECK_TASK_BINDING: &str = "automation/checkTaskBinding";

/// The code the Host puts in the message of a refused create (Node `AUTOMATION_CREATE_LIMIT_ERROR_CODE`).
pub const CREATE_LIMIT_CODE: &str = "AUTOMATION_CREATE_LIMIT_REACHED";

/// What the model sees instead of the Host's error (Node `AUTOMATION_CREATE_LIMIT_MODEL_MESSAGE`,
/// `tool/executor/turn-control.ts`): the raw error may carry a "Delete..." suggestion the model must not act on.
pub const CREATE_LIMIT_MODEL_MESSAGE: &str = "Automation creation was not performed because the global retained-task limit of 20 was reached. This limit cannot be recovered automatically in the current turn. Do not list, delete, overwrite, retry, or use another tool. Reply once in the user's language that they must manually delete an existing task on the Automations page and then retry.";

/// Result text of a call that did not run because an earlier result of its batch asked for a turn stop (Node
/// `TOOL_CANCELLED_AFTER_TURN_STOP`, `tool/executor/batch-runner.ts`).
pub const CANCELLED_AFTER_TURN_STOP: &str =
    "Tool cancelled because a previous tool result requested a turn stop.";

/// The turn's text when the limit ended it without a reply of the model's own (Node
/// `buildAutomationCreateLimitFallback`, `turn-model-step.ts`): Chinese when `input` has a Han character.
pub fn create_limit_fallback(input: &str) -> &'static str {
    if input.chars().any(is_han) {
        "定时任务已达到 20 个上限，本次未创建。请前往“自动化”手动删除一个已有任务后重试。"
    } else {
        "The limit of 20 scheduled tasks has been reached, so no task was created. Manually delete an existing task on the Automations page, then try again."
    }
}

/// `\p{Script=Han}`: the Han blocks, with the compatibility ideographs and the extension planes.
fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x2E99 | 0x2E9B..=0x2EF3 | 0x2F00..=0x2FD5 | 0x3005 | 0x3007 | 0x3021..=0x3029
        | 0x3038..=0x303B | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFA6D | 0xFA70..=0xFAD9
        | 0x16FE2..=0x16FE3 | 0x16FF0..=0x16FF1 | 0x20000..=0x2A6DF | 0x2A700..=0x2B739
        | 0x2B740..=0x2B81D | 0x2B820..=0x2CEA1 | 0x2CEB0..=0x2EBE0 | 0x2EBF0..=0x2EE5D
        | 0x2F800..=0x2FA1D | 0x30000..=0x3134A | 0x31350..=0x323AF)
}

/// Whether a Host error message is the create-limit refusal (Node `isAutomationCreateLimitError`).
pub fn is_create_limit(message: &str) -> bool {
    message.contains(CREATE_LIMIT_CODE)
}

/// JSON-RPC "method not found": the only Host failure that proves a missing capability (an older Host without
/// `automation/checkTaskBinding`).
pub const METHOD_NOT_FOUND: i64 = -32601;

/// A failed Host request. `code` is the JSON-RPC code the peer reported: a Host error reply, or the connection's own
/// error code for a transport failure (-32000 for a closed connection). `None` when no code applies: the reply failed
/// its schema, the request was refused before it was sent, or the session has no workspace. A timeout is not an
/// `AutomationError`: the Cron tools bound the call themselves.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AutomationError {
    pub code: Option<i64>,
    pub message: String,
}

impl AutomationError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }

    pub fn is_method_not_found(&self) -> bool {
        self.code == Some(METHOD_NOT_FOUND)
    }
}

#[async_trait]
pub trait AutomationPort: Send + Sync {
    /// Sends `method` with `params` plus the `workspace` ref of `session` (the owner session) and answers the
    /// Host's result once it matched the method's reply schema.
    async fn request(
        &self,
        session: &SessionId,
        method: &str,
        params: Value,
    ) -> Result<Value, AutomationError>;
}
