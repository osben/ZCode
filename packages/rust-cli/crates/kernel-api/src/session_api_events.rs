//! 内核事件与回合结局（docs/specs/rust-cli/README.md §7）；从 `session_api.rs` 拆出（800 行上限，工作线 F131），
//! 经 `session_api` 重新导出，路径不变。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Delivery;
use crate::env::WorkspaceRef;
use crate::ids::{CommandId, InteractionId, MessageId, ToolUseId, TurnId};
use crate::message::{CompactTrigger, Message, Usage};
use crate::model::{BlockDelta, ModelSelection};
use crate::orchestration::InteractionRequest;
use crate::permission::PermissionMode;
use crate::store::SessionMeta;
use crate::tool::{ToolOutput, ToolProgress};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum TurnOutcome {
    Success,
    Interrupted,
    /// 工具的 hook 要求停止（[`crate::orchestration::QueryStop::HookStopped`]）：不是失败，前端按成功结束显示；`-p` 的
    /// `terminal_reason` 是 `hook_stopped`（docs/specs/rust-cli/headless.md §3.6）。
    HookStopped,
    /// Stop hook 阻止继续（[`crate::orchestration::QueryStop::StopHookPrevented`]）：同 `HookStopped`，不是失败；`-p` 的
    /// `terminal_reason` 是 `stop_hook_prevented`（headless.md §3.6，工作线 F134）。
    StopHookPrevented,
    Failed {
        message: String,
        /// Fork: Node's error code for the failure ([`crate::model::ModelError::code`]), which the App localizes
        /// (`lastError.code`); `None` is the generic turn fault.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// Fork: the provider business failure (Node `lastError.attribution`: `providerErrorCode` is its code, with
        /// the status and retryability); `None` for a failure without a provider code.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<Box<crate::model::ProviderFailure>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
    /// 文件所在的机器（远端执行 F98，docs/specs/rust-cli/remote-exec.md §25.4.5：`/rewind` 把额外机器的写成
    /// `dev-a:README.md`）；主 env 不写出。
    #[serde(default, skip_serializing_if = "crate::ids::MachineName::is_primary")]
    pub machine: crate::ids::MachineName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedInput {
    pub command: CommandId,
    pub text: String,
    pub delivery: Delivery,
    /// Fork: what the queued item does when it drains (the App's queue item `kind`).
    #[serde(default, skip_serializing_if = "QueuedKind::is_text")]
    pub kind: QueuedKind,
    /// Fork: the execution state frozen when the input was submitted (Node's queued intent
    /// `mode`/`planEnabled`/`modelSelection`). The session applies it when the item starts its turn;
    /// `None` keeps the session's state (TUI inputs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<InputExecution>,
    /// Fork: the App input's intent ([`crate::input_intent`]); `text` stays the typed text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<Box<crate::input_intent::InputIntent>>,
    /// Fork: the composer edit lock on this item (Node `pendingInputEditLocks`, `editLock` in the App's queue item).
    /// Held in the session actor's memory only; it is not replayed after the agent process exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_lock: Option<QueueEditLock>,
}

impl QueuedInput {
    /// A plain text input without a frozen execution state.
    pub fn text(command: CommandId, text: String, delivery: Delivery) -> Self {
        Self {
            command,
            text,
            delivery,
            kind: QueuedKind::Text,
            execution: None,
            intent: None,
            edit_lock: None,
        }
    }
}

/// Fork: who holds the composer edit lock of a queued input (Node `PendingInputEditLock`). `client_id` is the
/// envelope's client, `input_origin` the trusted Host field (`desktop` or `mobile`), shown to the other clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueEditLock {
    pub editor_id: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_origin: Option<String>,
}

/// Fork: the kind of a queued input (Node's queue item `kind`: `sendText`, `sendGoalCommand`, `compact`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuedKind {
    /// A user input that opens a turn.
    #[default]
    Text,
    /// A `/goal <objective>` input: drains like text (the goal command is read from the text).
    Goal,
    /// A manual compaction queued behind the running turn; it is not a user message.
    Compact,
}

impl QueuedKind {
    pub fn is_text(&self) -> bool {
        matches!(self, Self::Text)
    }
}

/// Fork: the execution state an input was submitted with (Node's Submission `mode`, `planEnabled`,
/// `modelSelection`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputExecution {
    pub state: crate::permission::ExecutionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<ModelSelection>,
    /// Fork: the limits of the turn this input opens (automation id, hidden tools); the session keeps none of them.
    #[serde(
        default,
        skip_serializing_if = "crate::turn_limits::TurnLimits::is_empty"
    )]
    pub limits: crate::turn_limits::TurnLimits,
    /// Fork: the input named no mode and no plan switch (an automation run's limits alone; Node
    /// `resolveSubmittedExecutionState` gives no state then). `state` only records the session's state at submission:
    /// the session's state is left alone when the input starts, and a queue row shows no mode for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keeps_session_state: bool,
}

/// 只供显示的系统提示的级别（informational system 消息的 `level`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warning,
}

/// 内核事件。新增变体时同步更新前端与 spec §7。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KernelEvent {
    SessionCreated {
        meta: SessionMeta,
    },
    TitleChanged {
        title: String,
        /// Fork: where the title came from (Node `SessionTitleUpdated.source`); an event without it reads as
        /// `generated`.
        #[serde(default)]
        source: crate::title::Source,
    },
    /// Fork: a message's like or pin changed (specs/fork-rust-feedback-and-pins.md); the Rust counterpart of Node's
    /// `AssistantFeedbackUpdated` / `RowPinnedUpdated` events. In memory only, like Node's event store.
    MessageMarked {
        message: MessageId,
        mark: crate::message_mark::Mark,
    },
    ModelChanged {
        selection: ModelSelection,
    },
    /// 权限模式变了（修复线 F20 起只带权限模式，不会是 `Plan`；plan 开关见 [`KernelEvent::PlanChanged`]）。
    ModeChanged {
        mode: PermissionMode,
    },
    /// plan 开关变了（修复线 F20）。
    PlanChanged {
        enabled: bool,
    },
    TurnStarted {
        turn: TurnId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<CommandId>,
    },
    /// Fork (desktop App): the turn that just started makes no model call, like Node's `/goal X` control turn
    /// (`executionKind: "controlOnly"`): the App shows no work footer for it.
    TurnControlOnly {
        turn: TurnId,
    },
    /// Fork (D2): the end-of-turn browser screenshot of `turn`, appended before its `TurnFinished` (Node's
    /// `browser_turn_end` tool part, shown as one completed row). `display` is the `node_repl_images` display.
    BrowserTurnScreenshot {
        turn: TurnId,
        tool_use: ToolUseId,
        display: Value,
    },
    TurnFinished {
        turn: TurnId,
        outcome: TurnOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },
    /// 正文、thinking、工具输入的流式增量；`response` 是本回合内第几次模型响应。
    StreamDelta {
        turn: TurnId,
        response: u32,
        index: usize,
        delta: BlockDelta,
    },
    /// 一条消息已完整并已落库。
    MessageDone {
        message: Message,
    },
    /// Fork: the model started a tool call in response `response` of `turn` (block `index`); its input streams as
    /// [`KernelEvent::StreamDelta`] with `BlockDelta::InputJson` (Node `tool_input_start`).
    ToolInputStarted {
        turn: TurnId,
        response: u32,
        index: usize,
        tool_use: ToolUseId,
        name: String,
    },
    /// The call is scheduled, before hooks and the permission check (Node `ToolCallScheduled`).
    ToolScheduled {
        tool_use: ToolUseId,
        name: String,
        input: Value,
    },
    ToolStarted {
        tool_use: ToolUseId,
        name: String,
        input: Value,
    },
    ToolProgress {
        tool_use: ToolUseId,
        progress: ToolProgress,
    },
    ToolDone {
        tool_use: ToolUseId,
        output: ToolOutput,
    },
    /// Fork: an ACP agent's tool or plan row before it settles ([`crate::orchestration::QueryEvent::ExternalToolRow`]).
    ExternalToolRow {
        tool_use: ToolUseId,
        name: String,
        title: String,
        input: Value,
        running: bool,
    },
    /// Fork: the selects of the session's ACP agent (Node `external_agent_config_updated`; a turn's
    /// [`crate::orchestration::QueryEvent::ExternalAgentConfig`] or [`super::Command::PublishExternalAgentConfig`]).
    ExternalAgentConfig {
        agent: String,
        options: Vec<crate::external_agent_config::ExternalAgentConfigOption>,
    },
    /// Fork: a new ACP session replaced one that could not be loaded
    /// ([`crate::orchestration::QueryEvent::ExternalAgentContextReset`]); the timeline divider.
    ExternalAgentContextReset {
        agent: String,
    },
    /// Fork: the running ACP prompt went silent or spoke again ([`crate::orchestration::QueryEvent::ExternalAgentStatus`]).
    ExternalAgentStatus {
        agent: String,
        #[serde(flatten)]
        status: crate::orchestration::ExternalAgentStatus,
    },
    FileChanges {
        turn: TurnId,
        files: Vec<FileChange>,
        rewindable: bool,
        /// Fork: the message that opened the turn (the checkpoints' `prompt`), typed or
        /// model-only. The desktop's per-turn file queries address the turn by it; a turn opened
        /// by a background task notification has no typed user row to take it from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_input: Option<MessageId>,
    },
    InteractionAsked {
        interaction: InteractionId,
        request: InteractionRequest,
    },
    InteractionResolved {
        interaction: InteractionId,
        /// Fork: the answer refused the call (`Deny`, or `Unavailable` / `NoPrompts` where nobody can answer), or the
        /// prompt was withdrawn with its call. `Allow` and `AllowSession` are not refusals. The call will not run, so
        /// its card must not turn running (Node settles a denied prompt as `cancelled`).
        /// serde default false for journals written before this field.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        denied: bool,
    },
    ContextUsage {
        used_tokens: u64,
        max_tokens: u64,
        /// 生效的自动压缩阈值（[`crate::compaction::ContextOccupancy::compact_at`]，compact.md §2.3）。serde 缺省 None。
        #[serde(default)]
        compact_at: Option<u64>,
        /// Fork: [`crate::compaction::ContextOccupancy::window_tokens`]. serde default None.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_tokens: Option<u64>,
    },
    /// 上下文快满的提示（docs/specs/rust-cli/compact.md §2.1）：提交带用量的 assistant 与压缩结果之后重算。
    ContextNotice {
        notice: crate::compaction::ContextNotice,
    },
    /// 完成的主回合请求的输出速度（footer 的 TPS，tui-display.md §2.6，F105）：计量提交之后发，不落库。
    OutputSpeed {
        speed: crate::metering::OutputSpeed,
    },
    /// Fork: a completed model request (main or side), sent once its usage row is stored (Node
    /// `model_request_completed`, the source of `v4/telemetry/model-request-metrics`). Live only: it is not replayed.
    ModelRequestCompleted {
        call: Box<crate::metering::ModelCall>,
    },
    TasksChanged {
        tasks: Value,
    },
    QueueChanged {
        items: Vec<QueuedInput>,
    },
    /// 后台工作（命令、Monitor、后台子代理）的终态通知进了会话（工作线 F134：`status` 以前是字符串，tui 另写一份解析）。
    BackgroundWork {
        work: String,
        status: crate::env_shell::BackgroundStatus,
    },
    /// Fork (slice 5): the manual `/dream`'s `backgroundWorks` entry changed (Node's `BackgroundTaskStarted`, `Updated` and
    /// `Completed` with `taskKind: "dream"`). Live only: a dream that ended before a restart is not replayed.
    DreamWork {
        work: crate::dream::DreamWork,
    },
    CompactStarted {
        trigger: CompactTrigger,
    },
    CompactDone {
        boundary: MessageId,
    },
    /// 开始了的压缩失败了（docs/specs/rust-cli/compact.md §4.1）：`message` 是给用户的原因。自动压缩失败时回合照常继续。
    CompactFailed {
        trigger: CompactTrigger,
        message: String,
    },
    /// Fork (desktop): the compaction had too little history to summarize and did nothing (Node `skipped`, shown as
    /// "Context is up to date; no compression needed").
    CompactSkipped {
        trigger: CompactTrigger,
    },
    /// 历史被改写（rewind、编辑重发）；前端丢弃旧视图后重新取快照。
    HistoryRewritten {
        generation: u64,
    },
    /// Fork: the checkpoints of the turn opened by `turn_input` were all restored
    /// ([`crate::session_api::Command::RewindTurnFiles`]); the turn header's file summary flips to
    /// reverted and stops offering the rewind-files action.
    TurnFilesReverted {
        turn_input: MessageId,
    },
    /// Fork: a permission mode (full access or guarded) was granted from the permission ask `interaction`
    /// ([`crate::session_api::Command::GrantPermissionMode`]), right after the mode change. The desktop
    /// composer adopts the session mode once per grant (Node `config.permissionGrant`).
    PermissionGranted {
        interaction: String,
    },
    /// Fork: a plan tool (EnterPlanMode / ExitPlanMode call `tool_call`) set the plan switch to
    /// `enabled`, right after the plan change. The desktop composer adopts the plan switch once per
    /// transition (Node `config.planTransition`).
    PlanTransition {
        tool_call: String,
        enabled: bool,
    },
    /// Fork: the desktop goal changed (set, paused, resumed, evaluated, cleared); `goal` is the
    /// state after the change (Node `TargetChanged`, projected as the snapshot `goal`).
    GoalChanged {
        goal: Option<crate::goal::GoalState>,
    },
    /// Fork: a step of a desktop goal completion verification (Node `TargetCompletionVerification`), for the
    /// `goalVerify` timeline marker (specs/fork-rust-goal-verifier.md).
    GoalVerification {
        verification: crate::goal::GoalVerification,
        at_ms: u64,
    },
    /// Fork: the hook runs of one dispatch in `turn` (Node's `HookRun*` events), for the App's `hookInvocation` row
    /// and the blocked-prompt banner (specs/fork-rust-agent-parity.md HK-UP-01). Not stored.
    HookInvocation {
        turn: crate::ids::TurnId,
        invocation: crate::hooks::HookInvocation,
    },
    /// Fork: the human input of `turn` a UserPromptSubmit hook blocked: the message it would have committed, shown as
    /// the turn's `userInput` row. Not stored, not sent to the model.
    PromptBlocked {
        turn: crate::ids::TurnId,
        message: crate::message::Message,
    },
    /// Fork (slice 5): the reply of a local command that leaves nothing in the conversation (Node's `/dream` streams its text
    /// with a non-main `querySource` and never touches `messageHistory`): shown as an assistant row of `turn`. Not stored, not
    /// sent to the model, and gone from a cold load, as it is in Node (the cold rebuild reads only stored messages).
    DisplayReply {
        turn: crate::ids::TurnId,
        message: crate::message::Message,
    },
    /// 定时任务触发的界面行（tools-more.md §18.3，L22）：不进模型上下文、不落库，
    /// 紧接着是这次触发开的回合。`at` 是本地时间（`Oct 18 3:04pm`）；`fold` 有值时前端收起上一个 loop tick。
    ScheduledFire {
        at: String,
        kind: crate::cron::CronFireKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fold: Option<crate::cron::LoopFold>,
    },
    /// 只供显示的系统提示，不发给模型、不落库（L18：插话被 UserPromptSubmit 阻塞，
    /// docs/specs/rust-cli/query.md §4.2）。
    SystemNotice {
        level: NoticeLevel,
        text: String,
    },
    /// 会话的工作目录换了（EnterWorktree / ExitWorktree / `/cd`，F1）：前端的工作区只从这里与快照的
    /// `meta.workspace` 取（tools-more.md §11.4、tui-manage.md §7.1）。
    WorkspaceChanged {
        workspace: WorkspaceRef,
    },
    /// 扣住的同伴消息变了（cross-session.md §2.4，F28）：整份快照，界面的批准框只从它与
    /// [`SessionView::peer_held`] 取。
    PeerHeldChanged {
        held: Vec<crate::peers::HeldPeerMessage>,
    },
    /// 回合结束那一行的数据（tui-display.md §2.7，F118）：`TurnFinished` 之后、下一个回合之前发；只供显示，不落库。
    TurnDuration(crate::turn_duration::TurnDuration),
    /// 主线程模型请求的通知（重试、停顿、恢复）：不落库，前端用它显示重试与停顿
    /// （docs/specs/rust-cli/stall-visibility.md §3）。
    ModelNotice {
        notice: crate::model::ModelNotice,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SequencedEvent {
    pub seq: u64,
    pub event: KernelEvent,
    /// 会话的状态 revision（缺口 G1，docs/specs/rust-cli/app-protocol.md §6.4）：会话 actor 在可见状态变化时加一
    /// （回合开始与结束、消息落定、工具开始与结束、询问、队列、模式、模型、plan、标题、历史改写、压缩、工作区、子代理与
    /// 后台任务）；流式增量、进度、用量与只供显示的提示不加。新会话从 0 开始，只在 actor 的寿命内单调（进程重启后从 0
    /// 重来）。这条事件之后的值；serde 缺省 0。
    #[serde(default)]
    pub revision: u64,
}
