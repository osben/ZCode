//! 内置工具的名字（工作线 F126，docs/specs/rust-cli/README.md §4.1 第 8 条）：工具自己的 `Tool::name`、权限规则、hook 的
//! matcher、界面按名字的分支与按名字查的属性表都引用这里的常量；产品代码里不再写这些名字的字面量（边界检查拦）。
//! 测试可以照旧写字面量。旧名（`Task`、`KillShell` 等）在 [`crate::tool::LEGACY_TOOL_NAMES`]。

pub const AGENT: &str = "Agent";
pub const ASK_USER_QUESTION: &str = "AskUserQuestion";
pub const BASH: &str = "Bash";
pub const CRON_CREATE: &str = "CronCreate";
pub const CRON_DELETE: &str = "CronDelete";
pub const CRON_LIST: &str = "CronList";
/// Fork: the desktop agent's Host-backed Cron tools (specs/fork-rust-automations.md).
pub const CRON_PAUSE_SELF: &str = "CronPauseSelf";
pub const CRON_UPDATE: &str = "CronUpdate";
/// Fork: every Cron tool (the desktop's five): the incognito `automationTools` gate and the main-session-only rule
/// both read this one list.
pub const CRON_TOOLS: [&str; 5] = [
    CRON_CREATE,
    CRON_DELETE,
    CRON_LIST,
    CRON_UPDATE,
    CRON_PAUSE_SELF,
];
pub const EDIT: &str = "Edit";
pub const ENTER_PLAN_MODE: &str = "EnterPlanMode";
pub const ENTER_WORKTREE: &str = "EnterWorktree";
pub const EXIT_PLAN_MODE: &str = "ExitPlanMode";
pub const EXIT_WORKTREE: &str = "ExitWorktree";
pub const GLOB: &str = "Glob";
pub const GREP: &str = "Grep";
pub const LIST_AGENTS: &str = "ListAgents";
pub const LIST_MCP_RESOURCES: &str = "ListMcpResourcesTool";
/// Fork: the models this host has configured (Node `LIST_MODELS_TOOL_NAME`, specs/fork-rust-workflow-engine.md 9.69). It is
/// registered with the workflow tools but is not one of the ten: a call to it does not show a session used workflows.
pub const LIST_MODELS: &str = "ListModels";
/// Fork: code intelligence from language servers (specs/fork-rust-lsp.md "Tool (D2)"); main thread of the app-server only.
pub const LSP: &str = "LSP";
pub const MONITOR: &str = "Monitor";
/// 本工程没有这个工具：界面显示 App 与旧会话记下的调用、工作区信任的授权表按名字认它。
pub const MULTI_EDIT: &str = "MultiEdit";
pub const NOTEBOOK_EDIT: &str = "NotebookEdit";
/// Fork: the desktop agent's off-peak tools (specs/fork-rust-automations.md, slice 3).
pub const OFF_PEAK_CREATE: &str = "OffPeakCreate";
pub const OFF_PEAK_LIST: &str = "OffPeakList";
/// Fork: the ten dynamic-workflow tools (Node `DYNAMIC_WORKFLOW_TOOL_NAMES`, `core/src/tool/handlers/index.ts`;
/// specs/fork-rust-workflow-engine.md 9.2). They are named here and not registered before W7, and the rollout gate
/// stays closed until W9.
pub const AMEND_WORKFLOW: &str = "AmendWorkflow";
pub const CREATE_WORKFLOW: &str = "CreateWorkflow";
/// Fork (9.66, divergence 141): the settings keys a workflow confirmation window may adjust (Node
/// `WorkflowSettingsAdjustmentSchema`), shared by the protocol's reply filter and the tool's parse.
pub const WORKFLOW_SETTING_SUBAGENT_MODEL: &str = "subagent_model";
pub const WORKFLOW_SETTING_MAX_CONCURRENCY: &str = "max_concurrency";
pub const WORKFLOW_ADJUSTABLE_SETTINGS: [&str; 2] = [
    WORKFLOW_SETTING_SUBAGENT_MODEL,
    WORKFLOW_SETTING_MAX_CONCURRENCY,
];
pub const EVAL_WORKFLOW_SNIPPET: &str = "EvalWorkflowSnippet";
pub const FILL_WORKFLOW_HOLE: &str = "FillWorkflowHole";
pub const GET_WORKFLOW_RUN: &str = "GetWorkflowRun";
pub const LIST_SAVED_WORKFLOWS: &str = "ListSavedWorkflows";
pub const LIST_WORKFLOW_RUNS: &str = "ListWorkflowRuns";
pub const RESOLVE_WORKFLOW_QUESTION: &str = "ResolveWorkflowQuestion";
pub const RESUME_WORKFLOW_RUN: &str = "ResumeWorkflowRun";
pub const SAVE_WORKFLOW: &str = "SaveWorkflow";
/// Fork: every dynamic-workflow tool, in Node's order (`DYNAMIC_WORKFLOW_TOOL_NAMES`).
pub const DYNAMIC_WORKFLOW_TOOLS: [&str; 10] = [
    CREATE_WORKFLOW,
    AMEND_WORKFLOW,
    SAVE_WORKFLOW,
    LIST_SAVED_WORKFLOWS,
    EVAL_WORKFLOW_SNIPPET,
    LIST_WORKFLOW_RUNS,
    GET_WORKFLOW_RUN,
    RESUME_WORKFLOW_RUN,
    RESOLVE_WORKFLOW_QUESTION,
    FILL_WORKFLOW_HOLE,
];
/// Fork: every off-peak tool (the desktop's two): the incognito `automationTools` gate reads this list.
pub const OFF_PEAK_TOOLS: [&str; 2] = [OFF_PEAK_CREATE, OFF_PEAK_LIST];
/// 本工程没有这个工具：子代理的工具表与工作区信任的授权表按名字认它（与 shell 的名字无关）。
pub const POWER_SHELL: &str = "PowerShell";
pub const READ: &str = "Read";
pub const READ_MCP_RESOURCE: &str = "ReadMcpResourceTool";
pub const READ_MCP_RESOURCE_DIR: &str = "ReadMcpResourceDirTool";
/// Fork: a bot-group topic's resource (specs/fork-rust-topic-resource.md); app-server only.
pub const READ_TOPIC_RESOURCE: &str = "ReadTopicResource";
pub const REPORT_FINDINGS: &str = "ReportFindings";
pub const SCHEDULE_WAKEUP: &str = "ScheduleWakeup";
pub const SEND_MESSAGE: &str = "SendMessage";
pub const SEND_USER_MESSAGE: &str = "SendUserMessage";
pub const SKILL: &str = "Skill";
pub const TASK_CREATE: &str = "TaskCreate";
pub const TASK_GET: &str = "TaskGet";
pub const TASK_LIST: &str = "TaskList";
pub const TASK_OUTPUT: &str = "TaskOutput";
pub const TASK_STOP: &str = "TaskStop";
pub const TASK_UPDATE: &str = "TaskUpdate";
pub const TODO_WRITE: &str = "TodoWrite";
/// 搜索并加载延迟工具。
pub const TOOL_SEARCH: &str = "ToolSearch";
/// Fork (specs/fork-rust-tool-search-mode.md): the model-facing name of the search tool in local mode (Node
/// `LOCAL_TOOL_SEARCH_NAME`). The registry keeps [`TOOL_SEARCH`]; a call under this name resolves to it.
pub const LOCAL_TOOL_SEARCH: &str = "LocalToolSearch";
/// Fork: the local mode's wrapper that calls one deferred tool by name (Node `DEFERRED_TOOL_CALL_NAME`).
pub const DEFERRED_TOOL_CALL: &str = "DeferredToolCall";
/// 等连接中的 MCP 服务器。
pub const WAIT_FOR_MCP_SERVERS: &str = "WaitForMcpServers";
pub const WEB_FETCH: &str = "WebFetch";
pub const WEB_SEARCH: &str = "WebSearch";
pub const WRITE: &str = "Write";

/// Fork: the message of a cancelled call of a built-in tool, under Node hooks (Node `entry.cancellation`
/// `userVisibleMessage`, core `tool/executor/timeout.ts` `executeWithTimeout`; the texts are the handlers' own,
/// `tool/handlers/*.ts` and contracts `tools/websearch.ts`). `None` for a tool Node has no handler for: the pipeline
/// then sends Node's fallback, `Tool execution cancelled` (specs/fork-rust-agent-parity.md "Command hook stdin").
pub fn node_cancel_message(name: &str) -> Option<&'static str> {
    let message = match name {
        AGENT => {
            "Agent was cancelled before the subagent returned findings or background launch completed"
        }
        ASK_USER_QUESTION => "AskUserQuestion was cancelled before answers were returned",
        BASH => "Bash was cancelled and the child process was asked to stop",
        CRON_CREATE => "CronCreate was cancelled before the automation was created",
        CRON_DELETE => "CronDelete was cancelled before the automation was deleted",
        CRON_LIST => "CronList was cancelled before automations were returned",
        CRON_PAUSE_SELF => "CronPauseSelf was cancelled before the automation was paused",
        CRON_UPDATE => "CronUpdate was cancelled before the automation was updated",
        EDIT => "Edit was cancelled before the file operation completed",
        ENTER_PLAN_MODE => "EnterPlanMode was cancelled before plan mode was entered",
        EXIT_PLAN_MODE => "ExitPlanMode was cancelled before plan mode was exited",
        GLOB => "Glob was cancelled before file matches were returned",
        GREP => "Grep was cancelled before search results were returned",
        OFF_PEAK_CREATE => "OffPeakCreate was cancelled before the idle-time task was created",
        OFF_PEAK_LIST => "OffPeakList was cancelled before idle-time tasks were returned",
        READ => "Read was cancelled before file content was returned",
        READ_TOPIC_RESOURCE => "ReadTopicResource was cancelled before the resource was saved",
        SEND_MESSAGE => "SendMessage was cancelled before delivery status returned",
        SKILL => "Skill loading was cancelled before content was returned",
        TASK_OUTPUT => "TaskOutput was cancelled while waiting for the task",
        TASK_STOP => "TaskStop was cancelled before the stop request completed",
        TODO_WRITE => "TodoWrite was cancelled before todo state was updated",
        TOOL_SEARCH => "ToolSearch was cancelled",
        WEB_FETCH => "WebFetch was cancelled before the page could be processed",
        WEB_SEARCH => "WebSearch was cancelled",
        WRITE => "Write was cancelled before the file operation completed",
        _ => return None,
    };
    Some(message)
}

#[cfg(test)]
#[path = "tool_names_tests.rs"]
mod tests;
