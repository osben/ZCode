//! Fork (node_desktop): the Agent tool tells the model what the desktop agent does. Node runs an
//! Agent call in the foreground unless it passes `run_in_background: true`, so the zcode-rs
//! "background by default" guidance is replaced by Node's text (core `tool/handlers/agent.ts`,
//! contracts `tools/agent.ts`; specs/fork-rust-agent-parity.md).

use serde_json::{Value, json};

const GENERAL_PURPOSE: &str = "general-purpose";
const EXPLORE: &str = "Explore";

/// The zcode-rs description line about the default (prompts/tools/Agent.json).
const BACKGROUND_DEFAULT_LINE: &str = "- Subagents run in the background by default;";

/// The packaged continuation line allows name addressing, which Node does not support.
const UPSTREAM_CONTINUATION_LINE: &str = "- Use SendMessage with the agent's ID or name to continue a previously spawned agent with its context intact; a new Agent call starts fresh.";

/// Node's continuation line (core `tool/handlers/agent.ts`).
const NODE_CONTINUATION_LINE: &str = "- Use SendMessage with the agent's ID to continue a previously spawned agent with its context intact; a new Agent call starts fresh.";

/// Node's description line (core `tool/handlers/agent.ts`).
const NODE_BACKGROUND_LINE: &str = "- `run_in_background: true` runs the agent asynchronously; you'll be notified when it completes. Never fabricate or predict a pending agent's results — the notification is never something you write yourself; if the user asks before it arrives, say it's still running.";

const GENERAL_PURPOSE_PREFIX: &str = "You are an agent for ZCode.";
const NODE_GENERAL_PURPOSE_PREFIX: &str = "You are an agent for ZCode CLI.";
const GENERAL_PURPOSE_REDELEGATION_LINE: &str = "\n- You are already the dedicated agent for this task. Do the work directly — do not re-delegate your entire assignment to another single subagent.";

const EXPLORE_PREFIX: &str = "You are a file search specialist for ZCode. You excel at thoroughly navigating and exploring codebases.";
const NODE_EXPLORE_PREFIX: &str = "You are ZCode Explore, a file search and codebase research specialist for ZCode CLI. You excel at thoroughly navigating and exploring codebases.";

/// Node's last description line while the workflow tools are registered (core `tool/handlers/agent.ts`,
/// `buildAgentProviderDescription`; W9h, 9.64).
pub(crate) const CREATE_WORKFLOW_LINE: &str = "- If the user explicitly asks for a workflow (\"use a workflow\", \"with a workflow\", or the same request in any language that names a workflow as the means), the CreateWorkflow tool is mandatory: do not use this tool instead, however small the task.";

/// Node's `run_in_background` parameter description (contracts `tools/agent.ts`).
const NODE_PARAMETER: &str =
    "Set to true to run this agent in the background. You will be notified when it completes.";

/// The description with Node's background line in place of the zcode-rs one.
pub(crate) fn description(description: &str) -> String {
    description
        .split('\n')
        .map(|line| {
            if line.starts_with(BACKGROUND_DEFAULT_LINE) {
                NODE_BACKGROUND_LINE
            } else if line == UPSTREAM_CONTINUATION_LINE {
                NODE_CONTINUATION_LINE
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The desktop built-ins use Node's provider-visible prompt copy; other surfaces keep the lean prompts.
pub(crate) fn built_in_prompt(agent_type: &str, prompt: &str) -> String {
    match agent_type {
        GENERAL_PURPOSE => prompt
            .replacen(GENERAL_PURPOSE_PREFIX, NODE_GENERAL_PURPOSE_PREFIX, 1)
            .replace(GENERAL_PURPOSE_REDELEGATION_LINE, ""),
        EXPLORE => prompt.replacen(EXPLORE_PREFIX, NODE_EXPLORE_PREFIX, 1),
        _ => prompt.to_owned(),
    }
}

/// Node's SendMessage description (core `tool/handlers/send-message.ts`): no ListAgents anywhere
/// (Node has no such tool), local agents addressed by agentId.
const NODE_SEND_MESSAGE_DESCRIPTION: &str = "# SendMessage\n\nSend a message to another agent.\n\n```json\n{\"to\": \"agent_<uuid>\", \"summary\": \"assign task 1\", \"message\": \"start on task #1\"}\n```\n\nYour plain text output is NOT visible to other agents — to communicate with other agents, you MUST call this tool. Messages from agents are delivered automatically; you don't check an inbox. Refer to local agents by the `agentId` returned in the Agent spawn result. To resume a completed agent, use its `agentId`; it resumes in the background and you'll be notified when it finishes.";

/// Node's `to` parameter description (contracts `tools/send-message.ts`).
const NODE_SEND_MESSAGE_TO: &str =
    "Recipient: local agent ID returned by Agent (format agent_<uuid>).";

/// The SendMessage description Node serves on the desktop (the fork's cross-session text is
/// TUI/`-p` only).
pub(crate) fn send_message_description(_description: &str) -> String {
    NODE_SEND_MESSAGE_DESCRIPTION.to_owned()
}

/// The SendMessage schema with Node's `to` description.
pub(crate) fn send_message_schema(schema: &Value) -> Value {
    let mut schema = schema.clone();
    if let Some(parameter) = schema
        .pointer_mut("/properties/to")
        .and_then(Value::as_object_mut)
    {
        parameter.insert("description".to_owned(), json!(NODE_SEND_MESSAGE_TO));
    }
    schema
}

/// The input schema with Node's `run_in_background` description.
pub(crate) fn input_schema(schema: &Value) -> Value {
    let mut schema = schema.clone();
    if let Some(parameter) = schema
        .pointer_mut("/properties/run_in_background")
        .and_then(Value::as_object_mut)
    {
        parameter.insert("description".into(), json!(NODE_PARAMETER));
    }
    schema
}

#[cfg(test)]
#[path = "desktop_prompt_tests.rs"]
mod tests;
