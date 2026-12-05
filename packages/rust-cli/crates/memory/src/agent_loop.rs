//! Fork (specs/fork-rust-project-memory.md, slice 4): the memory agent loop (Node `core/src/memory/memory-agent-loop.ts`), shared by
//! the extraction and, in slice 5, `/dream`.
//!
//! The loop owns the order of events and nothing else. It renders each request from the entries so far through the host (Main's
//! renderer: Main's system, history and tool catalog, with only the prompt new), asks the host for one non-streaming reply, checks
//! every tool call against the memory agent policy before anything runs, hands the allowed calls to the host, and appends the
//! results in the calls' order. A call that did not pass, or whose result is missing, still gets a result: the provider rejects a
//! request that holds a tool call without one. The cancel token is read after every reply and before every batch, so a reply that
//! arrives after the session closed runs no tool.

use std::collections::HashMap;

use async_trait::async_trait;
use rust_cli_kernel_api::ids::{MessageId, ToolUseId};
use rust_cli_kernel_api::message::{
    AssistantMessage, ContentBlock, Message, StopReason, ToolResultContent, Usage, UserMessage,
    UserOrigin,
};
use rust_cli_kernel_api::model::{ModelError, ModelRequest};
use rust_cli_kernel_api::tool::ToolOutput;
use rust_cli_policy::memory_agent::{AgentScope, Verdict, evaluate_agent_call};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// The result Node gives a call the executor returned nothing for.
pub const MISSING_RESULT: &str = "Tool call returned no result";

/// One whole reply of the model (a non-streaming request).
#[derive(Clone, Debug)]
pub struct Reply {
    pub content: Vec<ContentBlock>,
    pub model: String,
    pub stop_reason: Option<StopReason>,
    pub usage: Option<Usage>,
}

/// A call that passed the policy.
#[derive(Clone, Debug)]
pub struct AgentCall {
    pub id: ToolUseId,
    pub name: String,
    pub input: Value,
}

/// What a call produced: its result and the messages that follow the results of the batch (a tool's attachments).
#[derive(Clone, Debug)]
pub struct Executed {
    pub id: ToolUseId,
    pub output: ToolOutput,
    pub after: Vec<Message>,
}

/// The environment of one memory agent run.
#[async_trait]
pub trait AgentHost: Send + Sync {
    /// The request for the entries so far.
    async fn render(&self, entries: &[Message]) -> Result<ModelRequest, String>;

    /// One non-streaming request. The host records the request's usage row, whatever its outcome (a failed or cancelled request
    /// that reached the model is a row too).
    async fn generate(
        &self,
        request: ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<Reply, ModelError>;

    /// Whether the request's tool catalog holds the tool.
    fn knows(&self, tool: &str) -> bool;

    /// Runs the calls (the host schedules them as Main does) and returns what it can account for, in any order.
    async fn execute(&self, calls: Vec<AgentCall>, cancel: &CancellationToken) -> Vec<Executed>;

    fn message_id(&self) -> MessageId;

    /// The request `index` (zero based) was built and is about to be sent (Node `onRequestStart`; the dream's progress label).
    fn request_started(&self, index: usize) {
        let _ = index;
    }
}

/// How a run ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ending {
    /// The model answered without a tool call, or the request budget ran out after its last batch.
    Finished { requests: usize },
    /// The token was cancelled; nothing ran after it.
    Aborted,
    /// A request failed, or a request could not be built. The run ends: there is no retry.
    Failed(String),
}

/// Node `runMemoryAgentLoop`. `entries` start as Main's history plus the prompt as the last user message.
pub async fn run_agent_loop(
    host: &dyn AgentHost,
    mut entries: Vec<Message>,
    max_requests: usize,
    scope: &AgentScope<'_>,
    cancel: &CancellationToken,
) -> Ending {
    run_agent_loop_in_place(host, &mut entries, max_requests, scope, cancel).await
}

/// [`run_agent_loop`] on entries the caller keeps, so it can read what the loop added (the dream's summary is the last assistant
/// text).
pub async fn run_agent_loop_in_place(
    host: &dyn AgentHost,
    entries: &mut Vec<Message>,
    max_requests: usize,
    scope: &AgentScope<'_>,
    cancel: &CancellationToken,
) -> Ending {
    for index in 0..max_requests {
        if cancel.is_cancelled() {
            return Ending::Aborted;
        }
        let request = match host.render(entries).await {
            Ok(request) => request,
            Err(message) => return Ending::Failed(message),
        };
        host.request_started(index);
        let reply = match host.generate(request, cancel).await {
            Ok(reply) => reply,
            Err(_) if cancel.is_cancelled() => return Ending::Aborted,
            Err(error) => return Ending::Failed(error.to_string()),
        };
        // The usage row is already written; a later abort must not erase a paid request.
        if cancel.is_cancelled() {
            return Ending::Aborted;
        }
        let assistant_id = host.message_id();
        let calls: Vec<(ToolUseId, String, Value)> = reply
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, input } => {
                    Some((id.clone(), name.clone(), input.clone()))
                }
                _ => None,
            })
            .collect();
        entries.push(Message::Assistant(AssistantMessage {
            id: assistant_id.clone(),
            content: reply.content,
            model: reply.model,
            stop_reason: reply.stop_reason,
            usage: reply.usage,
        }));
        if calls.is_empty() {
            return Ending::Finished {
                requests: index + 1,
            };
        }

        let mut denied: HashMap<ToolUseId, String> = HashMap::new();
        let mut allowed = Vec::new();
        for (id, name, input) in &calls {
            match evaluate_agent_call(name, input, host.knows(name), scope) {
                Verdict::Allowed => allowed.push(AgentCall {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                }),
                Verdict::Denied(reason) => {
                    denied.insert(id.clone(), reason);
                }
            }
        }
        let executed = if allowed.is_empty() {
            Vec::new()
        } else {
            host.execute(allowed, cancel).await
        };
        // Whatever the host returned after a close is dropped: the session no longer owns this run.
        if cancel.is_cancelled() {
            return Ending::Aborted;
        }
        let mut by_id: HashMap<ToolUseId, Executed> = executed
            .into_iter()
            .map(|done| (done.id.clone(), done))
            .collect();
        let mut after = Vec::new();
        for (id, _, _) in &calls {
            let (content, is_error) = match denied.remove(id) {
                Some(reason) => (text(reason), true),
                None => match by_id.remove(id) {
                    Some(done) => {
                        after.extend(done.after);
                        (done.output.content, done.output.is_error)
                    }
                    None => (text(MISSING_RESULT.to_owned()), true),
                },
            };
            entries.push(Message::User(UserMessage {
                id: host.message_id(),
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.clone(),
                    content,
                    is_error,
                }],
                origin: UserOrigin::ToolResult {
                    assistant: assistant_id.clone(),
                },
                intent: None,
                stall_execution: None,
                workflow_meta: None,
                epilogue_start: None,
            }));
        }
        entries.extend(after);
    }
    Ending::Finished {
        requests: max_requests,
    }
}

fn text(text: String) -> Vec<ToolResultContent> {
    vec![ToolResultContent::Text { text }]
}

#[cfg(test)]
#[path = "agent_loop_tests.rs"]
mod tests;
