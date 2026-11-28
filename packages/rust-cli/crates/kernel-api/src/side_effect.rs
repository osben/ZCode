//! Node `isWorkspaceMutatingToolCall` (contracts/src/tools/contract.ts), ported. A call is a workspace write unless it
//! is read-only (`Tool::is_read_only` on the call's input); otherwise its scope decides, and a name without a declared
//! scope counts as mutating (Node: "undeclared means untrusted"). The table gives Node's scope per Rust tool name, taken
//! from Node's tool handlers (`core/src/tool/handlers/*.ts`); a Rust name the table lists as `None` has no scope in those
//! sources and is mutating. A name the table does not list at all (MCP, plugin tools) is mutating too.

use serde_json::Value;

use crate::tool::Tool;
use crate::tool_names as names;

/// Node `ToolSideEffectScope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    None,
    Workspace,
    Git,
    Network,
    System,
    Session,
    UserInteraction,
}

impl Scope {
    /// Node's `ModelToolSideEffectScope` string.
    pub fn node_name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Workspace => "workspace",
            Self::Git => "git",
            Self::Network => "network",
            Self::System => "system",
            Self::Session => "session",
            Self::UserInteraction => "userInteraction",
        }
    }
}

/// Node's scope per Rust tool name. `None` = the sources declare no scope for it.
const TABLE: &[(&str, Option<Scope>)] = &[
    (names::AGENT, Some(Scope::Session)),
    (names::ASK_USER_QUESTION, Some(Scope::UserInteraction)),
    (names::BASH, Some(Scope::System)),
    (names::CRON_CREATE, Some(Scope::Workspace)),
    (names::CRON_DELETE, Some(Scope::Workspace)),
    (names::CRON_LIST, Some(Scope::None)),
    (names::CRON_PAUSE_SELF, Some(Scope::Workspace)),
    (names::CRON_UPDATE, Some(Scope::Workspace)),
    (names::EDIT, Some(Scope::Workspace)),
    (names::ENTER_PLAN_MODE, Some(Scope::Session)),
    (names::ENTER_WORKTREE, None),
    (names::EXIT_PLAN_MODE, Some(Scope::Session)),
    (names::EXIT_WORKTREE, None),
    (names::GLOB, Some(Scope::None)),
    (names::GREP, Some(Scope::None)),
    (names::LIST_AGENTS, None),
    (names::LIST_MCP_RESOURCES, None),
    (names::LIST_MODELS, Some(Scope::None)),
    (names::LSP, Some(Scope::None)),
    (names::MONITOR, None),
    (names::MULTI_EDIT, None),
    (names::NOTEBOOK_EDIT, None),
    (names::OFF_PEAK_CREATE, Some(Scope::Workspace)),
    (names::OFF_PEAK_LIST, Some(Scope::None)),
    (names::AMEND_WORKFLOW, Some(Scope::None)),
    (names::CREATE_WORKFLOW, Some(Scope::None)),
    (names::EVAL_WORKFLOW_SNIPPET, Some(Scope::Workspace)),
    (names::FILL_WORKFLOW_HOLE, Some(Scope::None)),
    (names::GET_WORKFLOW_RUN, Some(Scope::None)),
    (names::LIST_SAVED_WORKFLOWS, Some(Scope::None)),
    (names::LIST_WORKFLOW_RUNS, Some(Scope::None)),
    (names::RESOLVE_WORKFLOW_QUESTION, Some(Scope::None)),
    (names::RESUME_WORKFLOW_RUN, Some(Scope::None)),
    (names::SAVE_WORKFLOW, Some(Scope::Workspace)),
    (names::POWER_SHELL, None),
    (names::READ, Some(Scope::None)),
    (names::READ_MCP_RESOURCE, None),
    (names::READ_MCP_RESOURCE_DIR, None),
    (names::READ_TOPIC_RESOURCE, Some(Scope::Session)),
    (names::REPORT_FINDINGS, None),
    (names::SCHEDULE_WAKEUP, None),
    (names::SEND_MESSAGE, Some(Scope::Session)),
    (names::SEND_USER_MESSAGE, None),
    (names::SKILL, Some(Scope::Session)),
    (names::TASK_CREATE, None),
    (names::TASK_GET, None),
    (names::TASK_LIST, None),
    (names::TASK_OUTPUT, Some(Scope::None)),
    (names::TASK_STOP, Some(Scope::Session)),
    (names::TASK_UPDATE, None),
    (names::TODO_WRITE, Some(Scope::Session)),
    (names::TOOL_SEARCH, Some(Scope::None)),
    (names::WAIT_FOR_MCP_SERVERS, Some(Scope::None)),
    (names::WEB_FETCH, Some(Scope::Network)),
    (names::WEB_SEARCH, Some(Scope::Network)),
    (names::WRITE, Some(Scope::Workspace)),
    // Protocol tools the agents crate declares by literal name (Node: session scope).
    ("submit_result", Some(Scope::Session)),
    ("escalate", Some(Scope::Session)),
    ("RespondToCoordinator", Some(Scope::Session)),
];

/// Node's `metadata.riskLevel` per tool name, from the tool handlers (`core/src/tool/handlers/*.ts`; each handler's
/// `permission.riskLevel` equals it). Only names Node has a handler for are listed.
const RISK: &[(&str, &str)] = &[
    (names::AGENT, "low"),
    (names::AMEND_WORKFLOW, "low"),
    (names::ASK_USER_QUESTION, "low"),
    (names::BASH, "high"),
    (names::CREATE_WORKFLOW, "low"),
    (names::CRON_CREATE, "medium"),
    (names::CRON_DELETE, "medium"),
    (names::CRON_LIST, "low"),
    (names::CRON_PAUSE_SELF, "low"),
    (names::CRON_UPDATE, "medium"),
    (names::EDIT, "medium"),
    (names::ENTER_PLAN_MODE, "low"),
    (names::EVAL_WORKFLOW_SNIPPET, "low"),
    (names::EXIT_PLAN_MODE, "low"),
    (names::FILL_WORKFLOW_HOLE, "low"),
    (names::GET_WORKFLOW_RUN, "low"),
    (names::GLOB, "low"),
    (names::GREP, "low"),
    (names::LIST_MODELS, "low"),
    (names::LIST_SAVED_WORKFLOWS, "low"),
    (names::LIST_WORKFLOW_RUNS, "low"),
    (names::LSP, "low"),
    (names::OFF_PEAK_CREATE, "medium"),
    (names::OFF_PEAK_LIST, "low"),
    (names::READ, "low"),
    (names::READ_TOPIC_RESOURCE, "low"),
    (names::RESOLVE_WORKFLOW_QUESTION, "low"),
    (names::RESUME_WORKFLOW_RUN, "low"),
    (names::SAVE_WORKFLOW, "medium"),
    (names::SEND_MESSAGE, "low"),
    (names::SKILL, "low"),
    (names::TASK_OUTPUT, "low"),
    (names::TASK_STOP, "low"),
    (names::TODO_WRITE, "low"),
    (names::TOOL_SEARCH, "low"),
    (names::WAIT_FOR_MCP_SERVERS, "low"),
    (names::WEB_FETCH, "medium"),
    (names::WEB_SEARCH, "low"),
    (names::WRITE, "medium"),
    ("submit_result", "low"),
    ("escalate", "low"),
    ("RespondToCoordinator", "low"),
];

/// The MCP tool Node runs host-side Node code with (`mcp/index.ts`): not an ordinary network call.
const NODE_REPL_JS: &str = "mcp__node_repl__js";

/// The names Node's `PermissionService.isReadOnlyTool` lists: its fallbacks key on the name, never on the call.
const NODE_READ_ONLY_NAMES: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "WebSearch",
    "WebFetch",
    "TodoRead",
    "TodoWrite",
    "AskUserQuestion",
    "Agent",
    "Task",
    "Skill",
];

/// Node's `riskLevel` of a tool, as the PreToolUse and PermissionRequest hook inputs carry it: the handler's
/// declaration; for an MCP tool the `mcp/index.ts` rule (destructive high, read-only low, else medium; the host
/// `node_repl` `js` is high). A name Node has no handler for (a Rust-only tool) takes `PermissionService.getRiskLevel`
/// as Node would apply it to an unknown name: `low` for the names of its read-only list, else `medium`.
pub fn risk_level(name: &str, read_only: bool, destructive: bool) -> &'static str {
    if let Some((_, risk)) = RISK.iter().find(|(listed, _)| *listed == name) {
        return risk;
    }
    if name == NODE_REPL_JS {
        return "high";
    }
    if name.starts_with("mcp__") {
        return match (destructive, read_only) {
            (true, _) => "high",
            (false, true) => "low",
            (false, false) => "medium",
        };
    }
    if NODE_READ_ONLY_NAMES.contains(&name) {
        "low"
    } else {
        "medium"
    }
}

/// Node's `metadata.sideEffectScope` of a tool for the PreToolUse input: the handler's declaration, `network` for an
/// MCP tool (`system` for the host `node_repl` `js`). None for a name Node declares no scope for (the key is then
/// absent from the input).
pub fn declared_scope(name: &str) -> Option<&'static str> {
    if name == NODE_REPL_JS {
        return Some(Scope::System.node_name());
    }
    if name.starts_with("mcp__") {
        return Some(Scope::Network.node_name());
    }
    lookup(name).flatten().map(Scope::node_name)
}

/// The scope of the PermissionRequest input: [`declared_scope`], else Node's `PermissionService.resolveCapability`
/// fallback by name (`none` for its read-only list, else `workspace`). Only a Rust-only tool reaches the fallback.
pub fn permission_scope(name: &str) -> &'static str {
    declared_scope(name).unwrap_or(if NODE_READ_ONLY_NAMES.contains(&name) {
        "none"
    } else {
        "workspace"
    })
}

/// The table's entry for `name`: the outer `Option` is "listed", the inner one is the declared scope.
pub fn lookup(name: &str) -> Option<Option<Scope>> {
    TABLE
        .iter()
        .find(|(listed, _)| *listed == name)
        .map(|(_, scope)| *scope)
}

/// Node `isWorkspaceMutatingToolCall`. `read_only` is the call's own classification (`Tool::is_read_only(input)`).
pub fn is_workspace_mutating(name: &str, read_only: bool) -> bool {
    if read_only {
        return false;
    }
    match lookup(name) {
        Some(Some(scope)) => matches!(scope, Scope::Workspace | Scope::Git | Scope::System),
        // Declared without a scope, or not in the table at all: undeclared means mutating.
        Some(None) | None => true,
    }
}

/// The predicate for a call of `tool` with `input`: its own read-only classification (Bash reads the command), then
/// [`is_workspace_mutating`]. The query executor calls it when a call is admitted.
pub fn is_workspace_mutating_call(tool: &dyn Tool, input: &Value) -> bool {
    is_workspace_mutating(tool.name(), tool.is_read_only(input))
}

#[cfg(test)]
#[path = "side_effect_tests.rs"]
mod tests;
