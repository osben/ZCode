//! The run-log lines for what reaches a session's signal channel (specs/fork-rust-compaction-context-order.md, "Run log
//! events"). Node writes `background_task.notification.runtime_enqueued` and `subagent.response.runtime_enqueued` when it
//! puts the command into the runtime queue (`runtime-command-queue.ts:48`, `subagent-messages.ts:66`); the E2E case
//! `subagent-compact-delivery` orders the deliveries against a compaction from them. Level info: the release build writes
//! no debug lines.

use rust_cli_kernel_api::ids::{AgentId, SessionId};

/// A finished child's notice reached the session channel. `tool_use` is the Agent call it came from; `seq` is the
/// channel's sequence number, which makes the command id unique.
pub(crate) fn notice(session: &SessionId, agent: &AgentId, tool_use: Option<&str>, seq: u64) {
    let command = format!("runtime_command_notice_{seq}");
    match tool_use {
        Some(call) => tracing::info!(
            event = "background_task.notification.runtime_enqueued",
            session = %session,
            agentId = %agent,
            commandId = command,
            parentToolCallId = call,
            "background task notification enqueued"
        ),
        None => tracing::info!(
            event = "background_task.notification.runtime_enqueued",
            session = %session,
            agentId = %agent,
            commandId = command,
            "background task notification enqueued"
        ),
    }
}

/// A child's RespondToCoordinator message reached the session channel; `command` is its order in the channel and
/// `(response id, message length)` describe the message.
pub(crate) fn message(
    session: &SessionId,
    agent: &AgentId,
    tool_use: Option<&str>,
    command: u64,
    response: (&str, usize),
) {
    let (response_id, length) = response;
    let command = format!("runtime_command_message_{command}");
    match tool_use {
        Some(call) => tracing::info!(
            event = "subagent.response.runtime_enqueued",
            session = %session,
            agentId = %agent,
            commandId = command,
            parentToolCallId = call,
            responseId = response_id,
            messageLength = length as u64,
            "subagent response enqueued"
        ),
        None => tracing::info!(
            event = "subagent.response.runtime_enqueued",
            session = %session,
            agentId = %agent,
            commandId = command,
            responseId = response_id,
            messageLength = length as u64,
            "subagent response enqueued"
        ),
    }
}

#[cfg(test)]
#[path = "enqueue_log_tests.rs"]
mod tests;
