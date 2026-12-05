//! 会话存储与 Artifact 端口（docs/specs/rust-cli/README.md §5、§6）。
//!
//! 内核只提交“事实”（[`Fact`]），不知道记录格式。本地适配器 `node-store` 把事实映射成 Node 的
//! message / part / session_entry 记录（逐字节与 Node 一致）；云端适配器映射成自己的表。
//! 一个模型步骤的事实在一次 [`SessionStore::commit`] 里提交，事务成功后才返回回执。

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::env::{EnvPath, WorkspaceRef};
use crate::ids::{
    AgentId, ArtifactId, CommandId, MessageId, OwnerEpoch, SessionId, ToolUseId, TraceId, TurnId,
};
use crate::message::Message;
use crate::model::ModelSelection;
use crate::permission::PermissionMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Interactive,
    Subagent,
    Fork,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: SessionId,
    pub kind: SessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<SessionId>,
    pub workspace: WorkspaceRef,
    pub title: String,
    pub trace: TraceId,
    pub created_at_ms: u64,
    /// Fork: the incognito profile frozen at creation or at a prepared worktree's activation (`session.fork_incognito`);
    /// None for a normal session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incognito: Option<crate::incognito::IncognitoProfile>,
}

/// 对话分支切点（Node `session.revert`）：活动分支 = `kept` + 切点之后追加的消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertCursor {
    pub target: MessageId,
    pub kept: Vec<MessageId>,
    pub cut_after: MessageId,
    pub generation: u64,
}

/// 一次文件写入的 checkpoint（Node `runtime/workspace_checkpoint`，docs/specs/rust-cli/
/// session-lifecycle.md §4）。写入前后的内容在 `snapshot` 指向的 artifact 里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCheckpoint {
    /// `checkpoint_<uuid>`。
    pub id: String,
    /// 回合开始的那条 user 消息（Node `messageId` / `targetMessageId`）。
    pub prompt: MessageId,
    /// 发出这次工具调用的 assistant 消息（Node `toolMessageId`）。
    pub assistant: MessageId,
    pub tool_use: ToolUseId,
    pub snapshot: ArtifactRef,
    /// 改的是哪台机器上的文件（R3，remote-exec.md §20.7.5、§20.9）；主 env 不写出。额外机器的存成本工程的记录，
    /// Node / App 看不到。
    #[serde(default, skip_serializing_if = "crate::ids::MachineName::is_primary")]
    pub machine: crate::ids::MachineName,
}

/// 内核提交给存储的一条事实。新增变体时同步更新各存储适配器的映射与 spec §5。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Fact {
    MessageAppended {
        message: Message,
    },
    TitleChanged {
        title: String,
    },
    ModelSelected {
        selection: ModelSelection,
    },
    /// 旧的单值写法：权限模式值换模式并关掉 plan，`Plan` 只打开 plan（Node `resolveExecutionState`）。
    ModeChanged {
        mode: PermissionMode,
    },
    /// 执行状态（权限模式 × plan 开关）整体写入（修复线 F20，docs/specs/rust-cli/node-store.md §4.3）。
    ExecutionChanged {
        state: crate::permission::ExecutionState,
    },
    RevertSet {
        cursor: RevertCursor,
    },
    /// Fork (B3): the receipt of a permission mode grant from a permission ask (Node `runtime/permission_full_access`,
    /// `commitPermissionFullAccess`), committed in the grant's batch with its `ExecutionChanged`. `previous` and `next`
    /// are the session's execution state before and after; `queue_items` the ledger ids (`queue_<command>`) of the
    /// queued inputs whose frozen mode the grant rewrote.
    PermissionGranted {
        interaction: String,
        previous: crate::permission::ExecutionState,
        next: crate::permission::ExecutionState,
        queue_items: Vec<String>,
    },
    /// 本工程独有的状态，映射成带 `rust-cli/` 前缀的 session_entry（Node 忽略未知类型）。`kind` 取 [`entry_kinds`]。
    Entry {
        kind: String,
        id: String,
        data: Value,
    },
    /// 一次文件写入的 checkpoint；与对应的工具结果在同一批提交。
    CheckpointCreated {
        checkpoint: WorkspaceCheckpoint,
    },
    /// 代码回退已把这些 checkpoint 的写入撤销；之后的冷加载不再给出它们。
    CheckpointsRestored {
        checkpoints: Vec<String>,
    },
    /// 生成的会话标题（docs/specs/rust-cli/titles.md §4）。存储按 Node 的条件写入：当前标题来源仍是
    /// `default` / `first_input` / `generated`；不满足时这一批提交失败，什么都不写。`message` 是首条输入。
    TitleGenerated {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<MessageId>,
    },
    /// Fork (desktop App): the goal as Node's `session_target` row stores it (specs/fork-rust-agent-parity.md, Goals);
    /// `seen_at_ms` is the write time (`active_run_last_seen_at` while a stretch runs).
    GoalTargetSaved {
        goal: crate::goal::GoalState,
        seen_at_ms: u64,
    },
    /// Fork (desktop App): the goal was cleared (Node `clearSessionTarget`).
    GoalTargetCleared,
    /// Fork (desktop App): a goal completion verification step, a Node `target_completion_verification` session entry
    /// (specs/fork-rust-goal-verifier.md).
    GoalVerificationRecorded {
        verification: crate::goal::GoalVerification,
        at_ms: u64,
    },
    /// 用户选“总是允许”时加入本机项目规则集的规则（Node `local_setting(permission/ruleset)`，
    /// docs/specs/rust-cli/shell-permissions.md §5）；与交互的解决在同一批提交。
    PermissionRulesAdded {
        behavior: crate::permission::RuleBehavior,
        rules: Vec<crate::permission::PermissionRule>,
    },
    /// 本机项目的持久模式（Node `local_setting(permission/mode)`，docs/specs/rust-cli/config.md §2.2）：
    /// 用户切换模式时与 `ModeChanged` 同一批提交。`mode` 是 Node 的执行模式（切到 plan 时是切换前的模式）。
    ProjectModeSet {
        mode: crate::permission::PermissionMode,
    },
    /// 一次模型请求的计时与结果（Node `model_usage`，docs/specs/rust-cli/usage.md §2.2）：与这次响应的
    /// assistant 消息同批提交；没有提交消息（失败、丢弃的响应）时单独一批。
    ///
    /// 用量事实（这一个、`ToolCalled` 与 `TurnEnded` 的用量部分）是观测：存储写不进去时只放弃这一行并记日志，同批的
    /// 其他事实照常提交（usage.md §2.5，工作线 F77）。
    ModelCalled {
        call: crate::metering::ModelCall,
    },
    /// 一次工具调用（Node `tool_usage`，usage.md §2.3）：与它的工具结果同批提交。
    ToolCalled {
        call: crate::metering::ToolCall,
    },
    /// 回合结束（Node `turn_usage`，usage.md §2.4）：存储按当前轮的输入消息与用量行算出其余字段。
    TurnEnded {
        status: crate::metering::CallStatus,
    },
    /// 子代理调用关联到它的子会话（修复线 F2）：Node 的子代理查询（`subagent-session-query.ts`）从 tool part 的
    /// `state.metadata` 读 `childSessionId`、`agentId`、`agentType`。与这次调用的工具结果同批提交，排在结果与它的
    /// checkpoint 之后（[`crate::run_ledger::RunLedger`]）；主会话与子代理（它再派生的子代理）都记。
    SubagentLinked {
        tool_use: ToolUseId,
        agent: AgentId,
        child: SessionId,
        agent_type: String,
    },
    /// Fork (9.62, DWL-05): a completed call's result display (Node `completedToolPartMetadata`'s `display`), written into
    /// the tool part's `state.metadata.display` so a cold read draws the same card. Committed with the call's result,
    /// after it, like [`Fact::SubagentLinked`]. Only a successful result with a display `kind` has one.
    ToolDisplayed {
        tool_use: ToolUseId,
        display: Value,
    },
    /// Fork: the final value of one display mark of a stored message (`metadata.assistantFeedback` or
    /// `metadata.pinnedAt`, specs/fork-rust-feedback-and-pins.md). The store edits the message record in place; a
    /// message that is not in the session, or whose role does not take the mark, is `NotFound`.
    MessageMarked {
        message: MessageId,
        mark: crate::message_mark::Mark,
    },
    /// Fork: an input queued behind a running turn, Node's `session_input` row `admitted` (specs/fork-rust-agent-parity.md,
    /// Input ledger). Written again when the queued input is edited (the row's sequence is kept).
    ///
    /// The ledger facts are observations like the usage facts: a failed write drops only that row and is logged.
    InputAdmitted {
        input: AdmittedInput,
    },
    /// Fork: the queued input left the queue into a turn (`promoted`).
    InputPromoted {
        command: CommandId,
    },
    /// Fork: the queued input left the queue without a turn (`cancelled` with `reason`).
    InputCancelled {
        command: CommandId,
        reason: String,
    },
    /// Fork: the session was opened from the store; its queue did not survive. Every `admitted` row becomes `promoted`
    /// when its command is in `transcript`, else `discarded`/`session_resumed` (Node `discardPersistedPendingSteerInputs`).
    InputsResumed {
        transcript: Vec<CommandId>,
    },
}

/// Fork: a queued input as the `session_input` ledger stores it ([`Fact::InputAdmitted`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmittedInput {
    pub command: CommandId,
    /// Node's ledger `kind`: `sendText`, `sendGoalCommand` or `compact`.
    pub kind: String,
    pub delivery: InputDelivery,
    pub text: String,
}

/// Fork: Node's ledger `delivery` of a queued input (`startNow` inputs are never queued here).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InputDelivery {
    /// A steer (`Delivery::Steer`).
    Guide,
    Queue,
}

impl InputDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Guide => "guide",
            Self::Queue => "queue",
        }
    }
}

/// Fork: the `session_input` row of a command that left the queue without a turn ([`StoreQueries::settled_input`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledInput {
    /// `discarded` or `cancelled`.
    pub status: String,
    pub reason: Option<String>,
    /// The row's `delivery` (`startNow`, `guide` or `queue`).
    pub delivery: String,
}

/// 本机项目规则集的一次修改（`SessionStore::change_project_rules`）：`behavior` 这一类里先删 `remove`、再加
/// `add`（Node `applyPermissionUpdates` 的去重规则）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRulesChange {
    pub behavior: crate::permission::RuleBehavior,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<crate::permission::PermissionRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<crate::permission::PermissionRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactBatch {
    pub owner_epoch: OwnerEpoch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandId>,
    pub facts: Vec<Fact>,
    /// 这一批事实所属的当前轮（[`TurnAnchor::after`]）；没有时由存储自己推导（docs/specs/rust-cli/node-store.md §4，
    /// 修复线 F6）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnAnchor>,
}

/// 当前轮：开启它的真实用户输入与轮次 ID（Node `currentUserMessageId` 与 `turnTraceContext.turnId`）。
///
/// 会话状态的 owner（会话 actor、子代理的子会话）持有它并随批次给出：存储写父消息、`anchor.turnId` 与用量行的轮次时
/// 直接用，不再逐行从库里推导（node-store.md §4，修复线 F6，审查 R5-3）。`turn` 为 None 只出现在冷读取里（库里的
/// 输入没有 `anchor.turnId`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnAnchor {
    pub prompt: MessageId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnId>,
}

impl TurnAnchor {
    /// 提交 `facts` 时的当前轮：批次里正好有一条开启新回合的输入（[`crate::user_input::opens_turn`]）时是它，轮次 ID
    /// 由 `turn` 生成；没有时沿用 `current`；有几条时（复制历史）一个锚点表达不了，为 None，由存储按库推导。
    pub fn after(
        current: Option<&TurnAnchor>,
        facts: &[Fact],
        turn: impl FnOnce() -> TurnId,
    ) -> Option<TurnAnchor> {
        let mut prompts = facts.iter().filter_map(|fact| match fact {
            Fact::MessageAppended {
                message: Message::User(user),
            } if crate::user_input::opens_turn(user) => Some(&user.id),
            _ => None,
        });
        match (prompts.next(), prompts.next()) {
            (None, _) => current.cloned(),
            (Some(prompt), None) => Some(TurnAnchor {
                prompt: prompt.clone(),
                turn: Some(turn()),
            }),
            (Some(_), Some(_)) => None,
        }
    }
}

/// 事务成功后才返回；`sequence` 在一个会话内单调递增。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitReceipt {
    pub sequence: u64,
}

/// 冷加载结果：活动分支上的消息（已应用切点与压缩边界）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadedSession {
    pub meta: SessionMeta,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSelection>,
    /// 权限模式（修复线 F20 起不会是 `Plan`；旧实现给出 `Plan` 时按“plan 开、default”读）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionMode>,
    /// plan 开关（修复线 F20；serde 缺省 false）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan: bool,
    /// 还没有被代码回退撤销的文件 checkpoint，按写入顺序。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkpoints: Vec<WorkspaceCheckpoint>,
    /// 库里的当前轮（最后一条真实用户输入）：会话 actor 打开会话时以它为起点（[`FactBatch::turn`]）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnAnchor>,
    /// 当前轮已经结束、结果是错误（API 错误、轮数用尽等，Node `turn_usage.status = error`）。续写时据此判断最后一条
    /// 没有回答的 user 消息要不要补一条 assistant（docs/specs/rust-cli/session-lifecycle.md §6.3.1）。serde 缺省 false。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub last_turn_failed: bool,
    /// 只供显示的、最后一个压缩点之前的消息（工作线 F102，docs/specs/rust-cli/compact.md §5.1）：应用回退之后的完整链里
    /// 排在 `messages` 之前、不在 `messages` 里的那些，按存储顺序；不含最后一个压缩点的保留段（它们在 `messages` 里）。
    /// 模型侧的历史只是 `messages`；界面显示 `earlier ++ messages`。没有压缩点时为空（serde 缺省为空、为空时不写出）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Message>,
    /// Fork: the original usage of each assistant message in the last compaction's preserved segment. `messages` holds
    /// those messages with the usage cleared (Node `invalidateRuntimeTokenUsage`); the context usage cache totals read the
    /// original (Node `mainTurnCacheHitAggregateFromMessages`, specs/fork-rust-context-breakdown.md rule 6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preserved_usage: Vec<(MessageId, crate::message::Usage)>,
    /// Fork: the stored `anchor.sourceCommandId` of each typed user message ([`crate::session_api::SessionView::commands`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub commands: std::collections::BTreeMap<MessageId, CommandId>,
    /// Fork: the stored title is still automatic (`title_source` `default` or `first_input`, Node
    /// `isAutoTitlePending`), so a later input may retry the generated title.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_pending: bool,
    /// Fork: the stored `title_source`, so the session actor's view reports a renamed session as `custom` (Node
    /// `normalizeStoredTitleSource`). `None` when the store does not keep it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<crate::title::Source>,
    /// Fork (B3): the interaction of the last stored permission mode grant receipt (Node `restorePermissionGrantMarker`,
    /// `lastPermissionGrantId`), the composer's one-shot adoption key after a cold read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_grant: Option<String>,
    /// Fork (desktop App): the stored goal row (Node `session_target`), an interrupted active stretch already counted
    /// into `time_used_seconds` (Node `recoverInterruptedSessionTargetRun`); `iteration` is not stored (0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_target: Option<crate::goal::GoalState>,
    /// Fork (desktop App): the stored goal verification steps, the latest step per target and iteration, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goal_verifications: Vec<crate::goal::RecordedVerification>,
    /// Fork: the stored model of each assistant message (Node `providerId`, `modelId`, `reasoningLevel`), for the
    /// cold model switch divider ([`crate::session_api::SessionView::message_models`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub message_models: std::collections::BTreeMap<MessageId, ModelSelection>,
    /// Fork (9.62): the stored result display of each completed call (Node `metadata.display`), for the cold projection
    /// ([`crate::session_api::SessionView::tool_displays`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tool_displays: std::collections::BTreeMap<ToolUseId, Value>,
    /// Fork: the stored like and pin of each message (Node `metadata.assistantFeedback` and `metadata.pinnedAt`), for
    /// the cold projection ([`crate::session_api::SessionView::marks`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub marks: std::collections::BTreeMap<MessageId, crate::message_mark::Marks>,
    /// Fork: `meta.workspace.root` is the session's stored execution worktree (node-store `run_in_worktree`), so a
    /// root that is gone refuses the workspace tools (Node `getMissingExecutionWorktreeToolError`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_worktree: Option<crate::session_ops::ExecutionWorktreeFact>,
}

/// `/fork` 的新会话（docs/specs/rust-cli/session-lifecycle.md §6.5.2，Node 分叉对话的形状）：存储在一个事务里写完会话行、
/// 模型与模式、复制的消息、目标状态、时间线与分叉提示；B1.3 的受管 worktree 分叉在同一事务里写执行 worktree 列。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionFork {
    pub parent: SessionId,
    pub child: SessionId,
    pub created_at_ms: u64,
    /// 复制到这条消息为止（含）：按用户输入分叉（F75）是这一轮最后一条 assistant。Fork: `None` copies no history;
    /// only a selection side chat of a parent with nothing to inherit asks for it (Node copies zero messages there).
    pub through: Option<MessageId>,
    /// Fork: what the child is (specs/fork-rust-selection-side-chat.md). Absent reads as an ordinary fork.
    #[serde(default, skip_serializing_if = "ForkKind::is_fork")]
    pub kind: ForkKind,
    pub selection: ModelSelection,
    pub mode: PermissionMode,
    /// plan 开关（修复线 F20；serde 缺省 false）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan: bool,
    /// B1.3: the managed-worktree root the child executes in (Node `forkStableConversation`'s `targetCwd`;
    /// [`crate::session_api::ForkTarget`]). The store writes it as the child's execution worktree columns in the
    /// fork's own transaction — the row keeps the parent's workspace. Absent forks in the parent's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<crate::env::EnvPath>,
}

/// Fork: the kind of child a [`SessionFork`] writes. A side chat is Node's `selection_side_chat` task type: it inherits
/// the history for the model only, starts a blank pane, and copies no goal (specs/fork-rust-selection-side-chat.md).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkKind {
    #[default]
    Fork,
    SelectionSideChat,
}

/// Fork: the source of the reminder that ends a side chat's inherited history (Node `SELECTION_SIDE_CHAT_BOUNDARY`,
/// `session-fork-commit/builders.ts`). Node hides everything before it from the pane; the model reads it.
pub const SELECTION_SIDE_CHAT_SOURCE: &str = "selection_side_chat";

/// The boundary reminder's text, word for word as Node writes it.
pub const SELECTION_SIDE_CHAT_BOUNDARY: &str = "The preceding conversation was inherited from the parent task for reference only. Do not continue the parent's active work automatically; answer only new questions sent in this side chat. Modify the workspace only when the user explicitly asks you to do so in this side chat.";

impl ForkKind {
    pub fn is_fork(&self) -> bool {
        *self == Self::Fork
    }
}

/// [`SessionStore::fork`] 的回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkReceipt {
    /// 复制的消息数（Node `copiedMessageCount`）。
    pub copied: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: SessionId,
    pub title: String,
    pub updated_at_ms: u64,
    /// Fork: the creation time and the persisted outcome of the last turn (Node `session.last_outcome`).
    /// A cold sessions-index row must not report its last update as its creation, or every session as
    /// completed, because the Host stores those facts as authoritative.
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<String>,
    /// Fork: the session this one was forked from (Node cold summary `parentSessionId`). Without it the Host admits a
    /// cold fork as an ordinary session instead of inheriting its parent's project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<SessionId>,
    /// Fork: the stored `title_source` (`default`, `first_input`, `generated`, `custom`), which Node's cold summary
    /// normalizes into its `titleSource`. `None` for a session the store keeps no row or no source for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<String>,
    /// Fork: the session is incognito (its row has `fork_incognito`). Only the flag is projected, never the profile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incognito: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFilter {
    pub workspace: WorkspaceRef,
    pub limit: usize,
}

/// 会话列表的排序（修复线 F29，`/resume` 页的 Sort，docs/specs/rust-cli/tui-manage.md §10）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOrder {
    /// 按最近活动（`time_updated`）从新到旧。
    #[default]
    Updated,
    /// 按创建时间从新到旧。
    Created,
}

/// ← 项目页与 `/resume` 页的会话查询（修复线 F29，docs/specs/rust-cli/node-store.md §5.1）：App 任务列表的口径，
/// 可以不限目录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionQuery {
    pub environment: crate::ids::EnvironmentId,
    /// 只列这个目录的会话；None 是所有目录（“所有项目”）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<crate::env::EnvPath>,
    #[serde(default)]
    pub order: SessionOrder,
    pub limit: usize,
}

/// 查询结果里的一个会话。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: SessionId,
    /// 会话名（会话行的 `title`；没有时为空）。
    pub title: String,
    /// 会话的工作目录（会话行的 `directory`）。
    pub root: crate::env::EnvPath,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    /// 首条真实用户输入的文字（界面原文，最多 500 个字符）；还没有输入时为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
}

/// [`SessionStore::query_sessions`] 的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPage {
    pub sessions: Vec<SessionRecord>,
    /// 超出 `limit` 还有更多会话。
    #[serde(default)]
    pub more: bool,
}

/// Fork: what [`StoreQueries::persist_for_input`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Admission {
    /// A draft was persisted.
    pub persisted: bool,
    /// The first-input title it wrote over the `default` placeholder (`first_input`); `None` when the row kept its
    /// title or the input is blank. The caller hands it to the session actor ([`crate::session_api::Command::AdoptTitle`])
    /// before the input's hooks, as Node emits `SessionTitleUpdated` at the persistence.
    pub title: Option<String>,
}

/// Fork: one message of an imported session (`session/create` `importedHistory.messages`, source `claudeCode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedMessage {
    /// `true` for an assistant message, `false` for a user one (the only two roles the protocol admits).
    pub assistant: bool,
    pub content: String,
    pub timestamp: Option<u64>,
}

/// Fork: the history a `session/create` with `importedHistory` stores (specs/fork-rust-imported-history.md).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportedHistory {
    pub title: Option<String>,
    pub created_at: Option<u64>,
    pub updated_at: Option<u64>,
    pub messages: Vec<ImportedMessage>,
}

/// Fork: the share a `session/create` with `importedHistory.source = "sharedContext"` stores
/// (specs/fork-rust-imported-history.md, Shared context). The strings are already as Node's schema outputs them
/// (trimmed), and `provenance` keeps the schema's key order: it is written as the entry's `data`.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedContextImport {
    pub title: String,
    pub created_at: Option<u64>,
    pub markdown: String,
    /// `shareId`, `contextId?`, `shareUrl?`, `status?`, the hashes, `formatterVersion` and `installedArtifacts`.
    pub provenance: serde_json::Map<String, serde_json::Value>,
}

/// Fork: the text of the hidden message that holds a share's markdown, and its stored id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedContextText {
    pub message: MessageId,
    pub text: String,
}

/// Fork: Node's `SharedContextImportTransition` (`transitionSharedContextImport`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedContextTransition {
    pub context_id: String,
    /// The statuses the entry may be in; any other leaves it alone and the answer is `false`.
    pub expected: Vec<String>,
    pub status: String,
    /// Written as `sourceId` when set (the queue item that reserved the context).
    pub source_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StoreError {
    #[error("session not found: {session}")]
    NotFound { session: SessionId },
    #[error("stale owner epoch for {session}")]
    StaleOwner { session: SessionId },
    #[error("storage error: {message}")]
    Storage { message: String },
    #[error("not implemented: {what}")]
    Unsupported { what: String },
    /// Fork: a purge of the session started elsewhere on the shared database (Node's `session_purge` row and its
    /// triggers). Displays as Node's message, [`SESSION_DATA_DELETING`] (specs/fork-rust-agent-parity.md "Session
    /// runtime presence on the shared database").
    #[error("{}", SESSION_DATA_DELETING)]
    Deleting,
}

/// Fork: Node's error for a session whose purge started (`assertSessionNotDeleting` and the 0025 triggers).
pub const SESSION_DATA_DELETING: &str = "session-data.deleting";

/// Fork: this process's row for one open session in Node's `session_runtime_presence` (specs/fork-rust-agent-parity.md
/// "Session runtime presence on the shared database"). Node's `beginSessionDeletion` refuses to purge a session while
/// a foreign row with a live pid exists. Dropping the guard releases the row; [`RuntimePresence::none`] holds nothing
/// (a store or database without the protocol).
#[must_use = "dropping the guard releases the presence row"]
pub struct RuntimePresence(Option<Box<dyn FnOnce() + Send>>);

impl RuntimePresence {
    pub fn none() -> Self {
        Self(None)
    }

    /// A guard that runs `release` once, when it drops.
    pub fn new(release: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(release)))
    }

    /// Whether the guard holds a row.
    pub fn holds(&self) -> bool {
        self.0.is_some()
    }
}

impl Drop for RuntimePresence {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            release();
        }
    }
}

impl std::fmt::Debug for RuntimePresence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RuntimePresence")
            .field(&self.holds())
            .finish()
    }
}

/// 存储的错误到内核 API（工作线 F130，审查 K8）：会话不存在与不支持原样保留，其余给出存储的原文。以前 runtime 与 agents
/// 各写一份这个换算。
impl From<StoreError> for crate::session_api::KernelError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound { session } => Self::NotFound { session },
            StoreError::Unsupported { what } => Self::Unsupported { what },
            StoreError::StaleOwner { .. } | StoreError::Storage { .. } | StoreError::Deleting => {
                Self::Failed {
                    message: error.to_string(),
                }
            }
        }
    }
}

/// 前端记录（缺口 G2，docs/specs/rust-cli/app-protocol.md §5.2）：前端给出的不透明记录，挂在一个会话上。内核与存储
/// 不解释 `kind` 与 `data`：node-store 原样写成 `session_entry`（`type = kind`、`id = key`，同 key 覆盖）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrontendRecord {
    pub kind: String,
    pub key: String,
    pub data: Value,
}

/// 会话的生命周期（审查 K7）：建、提交、冷加载、列出、读回会话自己写的 entry、分叉、查询、改名、删除。方法都是必需的：
/// 包装层与新的适配器漏一个就编译失败（以前 16 个方法有缺省的 `Unsupported`）。
#[async_trait]
pub trait SessionStore: Send + Sync {
    async fn create(&self, meta: SessionMeta) -> Result<(), StoreError>;

    async fn commit(
        &self,
        session: &SessionId,
        batch: FactBatch,
    ) -> Result<CommitReceipt, StoreError>;

    async fn load(&self, session: &SessionId) -> Result<LoadedSession, StoreError>;

    async fn list(&self, filter: SessionFilter) -> Result<Vec<SessionSummary>, StoreError>;

    /// Fork: the hidden message of the shared context `context_id` (Node reads it at the turn that attaches the
    /// context, `turn.ts`): its stored id and text, `None` when the session has no such context. Stores without
    /// imported sessions answer `None`.
    async fn shared_context(
        &self,
        _session: &SessionId,
        _context_id: &str,
    ) -> Result<Option<SharedContextText>, StoreError> {
        Ok(None)
    }

    /// 这个会话经 `Fact::Entry` 写的某一种记录（[`entry_kinds`]），按写入顺序：`(id, data)`（跨会话的入站与回执在重开
    /// 会话时恢复，docs/specs/rust-cli/cross-session.md §2.2，F28）。只读。
    async fn entries(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<Vec<(String, Value)>, StoreError>;

    /// Node `/fork` 的新会话，一个事务写完（[`SessionFork`]）。目标消息不在原会话的 fork 源分支里时整批失败，不留会话行。
    async fn fork(&self, fork: SessionFork) -> Result<ForkReceipt, StoreError>;

    /// ← 项目页与 `/resume` 页的会话（修复线 F29，node-store.md §5.1）：只读。
    async fn query_sessions(&self, query: SessionQuery) -> Result<SessionPage, StoreError>;

    /// 给没有打开的会话改名（Node `setCustomSessionTitle`：标题来源记为 custom，不改活动时间）。会话不存在或已删除时
    /// `NotFound`。打开着的会话经它的 actor 改名（`Command::Rename`），不走这里。
    async fn rename(&self, session: &SessionId, title: &str) -> Result<(), StoreError>;

    /// 删除会话（Node `softDeleteSession`：记删除时刻，消息保留，之后不再读出与列出）。会话不存在时 `NotFound`；
    /// 已删除时什么都不做。
    async fn delete(&self, session: &SessionId) -> Result<(), StoreError>;
}

/// 本机设置（审查 K7；Node 的 `local_setting`，不进仓库的设置，与 `RuleSource::LocalSettings` 同一层）：项目的权限规则集与
/// 持久模式、工作区信任，另有群协作会话自己的规则集（在会话行里）。启动、`/permissions` 与信任框读写，不属于某个会话的事务。
#[async_trait]
pub trait LocalSettings: Send + Sync {
    /// 本机项目规则集（Node `local_setting(permission/ruleset)`，shell-permissions.md §5）：启动时读回，作为 LocalSettings
    /// 来源。
    async fn project_rules(
        &self,
        workspace: &WorkspaceRef,
    ) -> Result<crate::permission::ProjectRules, StoreError>;

    /// 改本机项目规则集（`/permissions`，docs/specs/rust-cli/tui-manage.md §1.1）：在一个事务里读当前值、按 Node 的写法
    /// 加或删、upsert，返回落库后的规则集。
    async fn change_project_rules(
        &self,
        workspace: &WorkspaceRef,
        change: ProjectRulesChange,
    ) -> Result<crate::permission::ProjectRules, StoreError>;

    /// 会话自己的规则集（Node `loadProjectPermissionRuleset`，修复线 F2）：Node 群协作会话的
    /// `session.permission.scope` 是 `session`，规则与模式只在会话行里，不读也不写本机项目的规则与持久模式。
    /// 其他会话为 None（规则在 [`Self::project_rules`]）。
    async fn session_rules(
        &self,
        session: &SessionId,
    ) -> Result<Option<crate::permission::ProjectRules>, StoreError>;

    /// 本机项目的持久模式（Node `getProjectPermissionMode`，docs/specs/rust-cli/config.md §2.2）：启动时读一次，作为新会话
    /// 的缺省模式；没有或不合法时为 None。
    async fn project_mode(
        &self,
        workspace: &WorkspaceRef,
    ) -> Result<Option<crate::permission::PermissionMode>, StoreError>;

    /// 工作区信任（docs/specs/rust-cli/workspace-trust.md §2.3）：按给出的顺序，返回 `candidates` 里第一个有信任记录的键；
    /// 都没有时为 None。只读。
    async fn trusted_workspace(
        &self,
        candidates: &[crate::workspace_trust::TrustKey],
    ) -> Result<Option<crate::workspace_trust::TrustKey>, StoreError>;

    /// 记下一个工作区已信任（upsert，workspace-trust.md §2.3）。
    async fn trust_workspace(
        &self,
        key: &crate::workspace_trust::TrustKey,
    ) -> Result<(), StoreError>;
}

/// Fork: the session mix of a session tree (Node `SessionTreeCounts`, `session/treeCounts`). The
/// running count is process-local (live runtimes) and stays with the protocol caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTreeCounts {
    pub total: u64,
    pub side_chats: u64,
    pub subagents: u64,
    pub workflow_sessions: u64,
    pub workflow_runs: u64,
}

/// Fork (specs/fork-rust-node-helper.md F3 "Session open and close"): where a session's row says it lives, the
/// workspace its Node helper session opens with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWorkspace {
    /// The row's (or the draft's) `directory`: the workspace path, never the directory an execution worktree runs in.
    pub directory: String,
    /// The row's non-empty `workspace_id`, a workspace identity; Rust's local rows have none.
    pub identity: Option<String>,
}

/// Fork: a session's execution worktree, stored in the Node `session` row (`execution_directory`,
/// `execution_branch`, fork migration `9002_fork_session_execution_worktree`). `directory` is the row's
/// `directory`: the parent workspace the session is listed under; `path` is where the session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionWorktree {
    pub directory: EnvPath,
    pub path: EnvPath,
    pub branch: Option<String>,
}

/// Fork: the ACP session a session's external agent resumes (Node `ForkAcpSessionBinding`,
/// `fork_acp_session_binding`, specs/acp-agent-runtime.md "S5"). `launch_key` is a digest of the launch config,
/// never the config itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSessionBinding {
    pub agent_id: String,
    pub acp_session_id: String,
    pub cwd: String,
    pub launch_key: String,
}

/// Fork: a session's ACP config state (Node `ForkAcpSessionConfig`, `readConfig`). `agent_id` is the binding's
/// agent, or the agent of the pending choices when there is no binding; `offered` is the last offered options
/// (display copy), `None` before the first turn or when the stored value is malformed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpSessionConfig {
    pub agent_id: Option<String>,
    pub offered: Option<Value>,
    pub choices: std::collections::BTreeMap<String, String>,
}

/// Fork: what a `session/eraseTree` deleted. `erased_roots` pairs each erased requested root with
/// the workspace its session row carried (read inside the delete transaction), for the
/// sessions-index announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErasedSessionTree {
    pub erased_ids: Vec<String>,
    pub erased_roots: Vec<(String, String)>,
}

/// Fork: one app-level usage query span (`v4/usage/stats`; Node `UsageQuerySpan`): an inclusive
/// `[since_ms, until_ms]` instant range plus the fixed offset days are bucketed with, and the
/// rollup-only extras the caller asked for (the raw-table fallback ignores the flags; specs/
/// fork-rust-agent-parity.md).
#[derive(Debug, Clone)]
pub struct AppUsageSpan {
    pub since_ms: i64,
    pub until_ms: i64,
    pub tz_offset_ms: i64,
    pub filters: AppUsageFilters,
    pub include_facets: bool,
    pub hourly: bool,
    pub top_sessions: bool,
}

/// Fork: the App Usage filters (Node `appUsageFiltersSchema`). Only the rollup can answer a
/// non-empty filter; the raw-table fallback refuses it with `usage_rollup_unavailable`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageFilters {
    pub model_ids: Vec<String>,
    pub provider_ids: Vec<String>,
    pub query_sources: Vec<String>,
    pub workspace_keys: Vec<String>,
}

impl AppUsageFilters {
    pub fn is_empty(&self) -> bool {
        self.model_ids.is_empty()
            && self.provider_ids.is_empty()
            && self.query_sources.is_empty()
            && self.workspace_keys.is_empty()
    }
}

/// The error message Node throws when neither the rollup nor the raw tables can answer a read
/// correctly; stores report it as `StoreError::Storage` with exactly this message.
pub const USAGE_ROLLUP_UNAVAILABLE: &str = "usage_rollup_unavailable";

/// Fork: the aggregated rows of one span (Node `queryAppUsage` result). The three `Option`
/// groups and the reason are rollup territory: the raw-table fallback leaves them `None` and
/// sets `rollup_fallback_reason` (protocol layer logs it like Node's "App Usage rollup
/// unavailable" warn).
#[derive(Debug, Clone, Default)]
pub struct AppUsageRows {
    pub totals: AppUsageTotals,
    pub turn_totals: AppUsageTurnTotals,
    pub tool_totals: AppUsageToolTotals,
    pub models: Vec<AppUsageModelRow>,
    pub tools: Vec<AppUsageToolRow>,
    pub days: Vec<AppUsageDayRow>,
    pub day_models: Vec<AppUsageDayModelRow>,
    pub facets: Option<AppUsageFacets>,
    pub hourly_tokens: Option<Vec<i64>>,
    pub top_sessions: Option<Vec<AppUsageSessionRow>>,
    pub rollup_fallback_reason: Option<String>,
}

/// Token totals over the span (Node `appUsageTotalsSchema`); the averages are null when no row
/// carries the column.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageTotals {
    pub total_tokens: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cache_read_tokens: i64,
    pub model_request_count: i64,
    pub model_error_count: i64,
    pub avg_time_to_first_token_ms: Option<f64>,
}

/// Turn/session totals (completed turns only for the averages and the per-session sums).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageTurnTotals {
    pub total_sessions: i64,
    pub total_turns: i64,
    pub avg_turn_duration_ms: Option<f64>,
    pub longest_session_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageToolTotals {
    pub tool_call_count: i64,
    pub tool_error_count: i64,
}

/// `model_id` is `Option` on purpose: the raw tables can hold NULL model ids and Node's raw
/// path keeps them null in the models list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageModelRow {
    pub model_id: Option<String>,
    pub total_tokens: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub request_count: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageToolRow {
    pub tool_name: String,
    pub call_count: i64,
    pub error_count: i64,
    pub avg_duration_ms: Option<f64>,
}

/// One local day (index = floor((started_at + tz_offset_ms) / 86_400_000)).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageDayRow {
    pub day_index: i64,
    pub total_tokens: i64,
    pub turn_count: i64,
    pub tool_call_count: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageDayModelRow {
    pub day_index: i64,
    pub model_id: Option<String>,
    pub total_tokens: i64,
}

/// Rollup-only facet values for the App's filter menus.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageFacets {
    pub models: Vec<String>,
    pub providers: Vec<String>,
    pub query_sources: Vec<String>,
    pub workspaces: Vec<String>,
}

/// Rollup-only top-sessions entry (already sorted by the store).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUsageSessionRow {
    pub session_id: String,
    pub title: Option<String>,
    pub workspace_key: String,
    pub total_tokens: i64,
    pub turn_count: i64,
    pub duration_ms: i64,
}

/// Fork: one session's incremental token totals (`v4/conversation/usage`; Node
/// `queryTaskUsage`). `input_baseline_by_source` keeps first-seen order (main_turn /
/// subagent / workflow_child), matching Node's object key order on the wire.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskUsageTotals {
    pub total_tokens: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cache_read_tokens: i64,
    pub model_request_count: i64,
    pub model_error_count: i64,
    pub input_baseline_by_source: Vec<(String, i64)>,
}

/// 用量的只读查询与前端记录（审查 K7）：前端经 `Kernel::queries` 直接用，不经会话 actor（这些都不是会话状态）。以前
/// runtime 为它们各写一个透传的 `Kernel` 方法，加一个查询要改 9 个文件。
#[async_trait]
pub trait StoreQueries: Send + Sync {
    /// `/usage` 的 API 时长（docs/specs/rust-cli/usage.md §4）：会话及其子代理子会话里成功请求的耗时之和。
    async fn metering(
        &self,
        session: &SessionId,
    ) -> Result<crate::metering::SessionMetering, StoreError>;

    /// footer 的请求统计（docs/specs/rust-cli/usage.md §4.1，修复线 F27）：本会话完成的主回合请求在用量表里的聚合；
    /// 修复线 F112 起子会话给出它完成的子代理请求（子代理的行只在子会话，主会话的结果不变）。每次都从行聚合，不缓存。
    async fn request_stats(
        &self,
        session: &SessionId,
    ) -> Result<crate::metering::RequestStats, StoreError>;

    /// 活动统计的原始聚合（usage.md §5.2）：只读的聚合查询。今天与时区偏移由调用方给（`Kernel::activity` 取注入的时钟）。
    async fn activity(
        &self,
        query: crate::metering::ActivityQuery,
    ) -> Result<crate::metering::ActivityStats, StoreError>;

    /// 写一条前端记录（缺口 G2）：同 key 覆盖，不推进会话的活动时间。会话不存在时 `NotFound`。
    async fn put_record(
        &self,
        session: &SessionId,
        record: &FrontendRecord,
    ) -> Result<(), StoreError>;

    /// 这个会话里某一种前端记录，按写入顺序（缺口 G2）。
    async fn records(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<Vec<FrontendRecord>, StoreError>;

    /// Fork: the `discarded` or `cancelled` ledger row of a queued command (Node `loadPersistentCommandFacts`); `None`
    /// when the command has no row or its row is `admitted`, `promoted` or `failed`. Stores without the ledger: `None`.
    async fn settled_input(
        &self,
        _session: &SessionId,
        _command: &CommandId,
    ) -> Result<Option<SettledInput>, StoreError> {
        Ok(None)
    }

    /// Fork: the tree mix of the given roots, descendants through the session-tree child task
    /// types (Node `countSessionTree`; archived included, forks never walked into).
    async fn session_tree_counts(
        &self,
        _root_ids: Vec<String>,
    ) -> Result<SessionTreeCounts, StoreError> {
        Err(StoreError::Unsupported {
            what: "session tree counts".to_owned(),
        })
    }

    /// Fork: ids of the roots plus their tree descendants (Node `listSessionTreeIds`).
    async fn session_tree_ids(&self, _root_ids: Vec<String>) -> Result<Vec<String>, StoreError> {
        Err(StoreError::Unsupported {
            what: "session tree ids".to_owned(),
        })
    }

    /// Fork: tree sessions with a child outside the tree, a fork whose copied parts still point
    /// at their files (Node `listSessionTreeIdsWithSurvivingChildren`).
    async fn session_tree_ids_with_surviving_children(
        &self,
        _root_ids: Vec<String>,
    ) -> Result<Vec<String>, StoreError> {
        Err(StoreError::Unsupported {
            what: "session tree surviving children".to_owned(),
        })
    }

    /// Fork: registers this process's runtime of `session` in Node's `session_runtime_presence` before the session
    /// loads or is created (Node `registerSessionRuntime`). `Deleting` when a purge of it started elsewhere: the
    /// presence insert is the barrier. The default holds nothing (a store without the protocol).
    async fn register_runtime(&self, _session: &SessionId) -> Result<RuntimePresence, StoreError> {
        Ok(RuntimePresence::none())
    }

    /// Fork: `Deleting` when any of `sessions` has a purge row (Node `assertSessionNotDeleting`, the request gate).
    async fn assert_not_deleting(&self, _sessions: &[SessionId]) -> Result<(), StoreError> {
        Ok(())
    }

    /// Fork: the owned tree of each root (Node `listOwnedSessionTrees`): the root and its owned descendants, empty when the
    /// root row does not exist. Used by session-data measure and purge.
    async fn list_owned_session_trees(
        &self,
        _roots: &[SessionId],
    ) -> Result<Vec<(SessionId, Vec<SessionId>)>, StoreError> {
        Err(StoreError::Unsupported {
            what: "owned session trees".to_owned(),
        })
    }

    /// Fork: for each session, the other undeleted sessions that name one of its artifacts (Node `listArtifactReferrers`).
    /// Only sessions that have referrers appear in the result.
    async fn list_artifact_referrers(
        &self,
        _sessions: &[SessionId],
    ) -> Result<Vec<(SessionId, Vec<SessionId>)>, StoreError> {
        Err(StoreError::Unsupported {
            what: "artifact referrers".to_owned(),
        })
    }

    /// Fork: hard-delete the rows of the owned trees of `sessions` (Node `purgeSessions`). The caller removed the files.
    async fn purge_session_rows(&self, _sessions: &[SessionId]) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "purge session rows".to_owned(),
        })
    }

    /// Fork: the permanent-deletion snapshot of the owned tree of `root` (Node `inspectSessionDeletion`). `Unsupported`
    /// for a store without the shared database; the protocol answers `method_not_found` then.
    async fn inspect_session_deletion(
        &self,
        _root: &SessionId,
    ) -> Result<crate::session_deletion::SessionDeletionSnapshot, StoreError> {
        Err(StoreError::Unsupported {
            what: "session deletion inspect".to_owned(),
        })
    }

    /// Fork: writes the `deleting` barrier rows for the tree of `root` in one `BEGIN IMMEDIATE` transaction (Node
    /// `beginSessionDeletion`). `retained` holds `(session, artifact)` pairs whose files survive. A refusal is
    /// `DeletionBegin::Running` or `Changed`, not an error.
    async fn begin_session_deletion(
        &self,
        _root: &SessionId,
        _revision: &str,
        _operation_id: &str,
        _retained: &[(SessionId, String)],
    ) -> Result<crate::session_deletion::DeletionBegin, StoreError> {
        Err(StoreError::Unsupported {
            what: "session deletion begin".to_owned(),
        })
    }

    /// Fork: purges the rows of the tree of `root` and marks its barrier rows `deleted` (Node `completeSessionDeletion`).
    /// The caller removed the files first.
    async fn complete_session_deletion(&self, _root: &SessionId) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "session deletion complete".to_owned(),
        })
    }

    /// Fork: hard-delete the trees of the given roots in one `BEGIN IMMEDIATE` transaction (Node
    /// `deleteSessionTree`, with the fork-usage preserve step inside it). The caller closes open
    /// runtimes first.
    async fn erase_session_tree(
        &self,
        _root_ids: Vec<String>,
    ) -> Result<ErasedSessionTree, StoreError> {
        Err(StoreError::Unsupported {
            what: "session tree erase".to_owned(),
        })
    }

    /// Fork: the aggregated usage rows of one span (`v4/usage/stats`). The default answers
    /// `Unsupported`: a store without the app-level read gets the empty snapshot from the protocol
    /// layer (Node's missing-usageStore guard).
    async fn app_usage(&self, _span: AppUsageSpan) -> Result<AppUsageRows, StoreError> {
        Err(StoreError::Unsupported {
            what: "app usage".to_owned(),
        })
    }

    /// Fork: one session's incremental token totals (`v4/conversation/usage`).
    async fn task_usage(&self, _session: &SessionId) -> Result<TaskUsageTotals, StoreError> {
        Err(StoreError::Unsupported {
            what: "task usage".to_owned(),
        })
    }

    /// Fork: the App's subagent directory (`session/subagents`): the parent row plus the subagent
    /// tool parts of the active branch (node-store `subagent_rows`).
    async fn subagent_rows(&self, _session: &SessionId) -> Result<Value, StoreError> {
        Err(StoreError::Unsupported {
            what: "subagent rows".to_owned(),
        })
    }

    /// Fork: the persisted subagent child sessions under `root`, reached through subagent child rows only (a side
    /// chat or workflow child stops the walk: it is a top-level session for the agents it spawns). The agents crate
    /// starts a notice forwarder for each when `root` opens (specs/fork-rust-agent-parity.md, "After a restart, and
    /// on a remote executor").
    async fn subagent_child_ids(&self, _root: &SessionId) -> Result<Vec<SessionId>, StoreError> {
        Err(StoreError::Unsupported {
            what: "subagent child ids".to_owned(),
        })
    }

    /// Fork: the child rows for the collected candidate ids, resolved by id like Node's
    /// `getSession` per candidate (missing ids are absent).
    async fn subagent_children(&self, _ids: Vec<String>) -> Result<Value, StoreError> {
        Err(StoreError::Unsupported {
            what: "subagent children".to_owned(),
        })
    }

    /// Fork: the stored row behind the session-list reconcile (Node `reconcileSessions` reads
    /// `getSession`, soft-deleted rows included): `{directory, workspaceId, title, titleSource,
    /// timeCreated, timeUpdated, timeTitleUpdated, timeDeleted, lastOutcome}`; `None` when the
    /// session has no row. Stores without that read answer `Unsupported`.
    async fn reconcile_row(&self, _session: &SessionId) -> Result<Option<Value>, StoreError> {
        Err(StoreError::Unsupported {
            what: "reconcile row".to_owned(),
        })
    }

    /// Fork: the session is a draft the store has not persisted yet (Node `persistence:
    /// "deferred"`, specs/fork-agent-runtime-selection.md "Draft prewarm in Rust mode"). Stores
    /// that write every session at create answer `false`.
    async fn is_draft(&self, _session: &SessionId) -> Result<bool, StoreError> {
        Ok(false)
    }

    /// Fork: drops the session if it is still a draft and answers whether it did, in one step,
    /// so a concurrent first write either materializes before (`false`) or finds the draft gone.
    async fn discard_draft(&self, _session: &SessionId) -> Result<bool, StoreError> {
        Ok(false)
    }

    /// Fork: the session is a draft that never got a row: still held, or dropped without one. The
    /// sessions index skips it either way (Node `isDraftSession`), so a flush racing a deferred
    /// close cannot publish it.
    async fn is_rowless_draft(&self, _session: &SessionId) -> Result<bool, StoreError> {
        Ok(false)
    }

    /// Fork: the admission of a session's input (Node `admitInputCommand` →
    /// `ensureSessionPersistedForExternalActivity(input.text)`): persists a draft with the input's first-input title,
    /// or gives a stored row still on the `default` placeholder that title, before the input's hooks run (see
    /// [`Admission`]); `NotFound` when a deferred close dropped it first.
    async fn persist_for_input(
        &self,
        _session: &SessionId,
        _input: &str,
    ) -> Result<Admission, StoreError> {
        Ok(Admission::default())
    }

    /// Fork: Node `persistImportedSessionHistory` for the `claudeCode` source: persists the session (a draft gets its
    /// row), sets its title (`custom`) and times, and writes the history as message and part rows. The caller opens
    /// the session again afterwards, so the history is loaded. Stores without it answer `Unsupported`.
    async fn import_history(
        &self,
        _session: &SessionId,
        _history: &ImportedHistory,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "imported history".to_owned(),
        })
    }

    /// Fork: Node `commitSharedContextImportBundle` for a `sharedContext` import: persists the session (a draft gets
    /// its row), sets its title and times, and writes the hidden context message with its text part and the
    /// `v4/shared_context_import` entry in one transaction. Importing the same share twice writes nothing. The caller
    /// opens the session again afterwards. Stores without it answer `Unsupported`.
    async fn import_shared_context(
        &self,
        _session: &SessionId,
        _import: &SharedContextImport,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "shared context import".to_owned(),
        })
    }

    /// Fork: the session's `sharedContextImport` snapshot field (Node `cold-event-merge.ts`): `{contextId, title,
    /// shareUrl, status}` when the share's entry has them, `{title}` for an older entry, `None` when the session holds no
    /// shared context message. Stores without imported sessions answer `None`.
    async fn shared_context_state(
        &self,
        _session: &SessionId,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        Ok(None)
    }

    /// Fork: Node `transitionSharedContextImport`: moves the entry of `transition.context_id` (and the context
    /// message's `sharedContextStatus`) to `transition.status` when it is in one of the expected statuses. `false`
    /// when there is no such entry or it is in another status.
    async fn transition_shared_context(
        &self,
        _session: &SessionId,
        _transition: &SharedContextTransition,
    ) -> Result<bool, StoreError> {
        Err(StoreError::Unsupported {
            what: "shared context transition".to_owned(),
        })
    }

    /// Fork: the workspace key the session's row is listed under (Node `workspaceID ?? directory`, the
    /// `workspaceKey` of `resolveWorkspaceRefFromId`): a remote identity when the row has one, else the directory.
    /// Never the directory it runs in (an execution worktree); `None` for an unknown session. Stores without that
    /// read answer `Unsupported`.
    async fn session_workspace_key(
        &self,
        _session: &SessionId,
    ) -> Result<Option<String>, StoreError> {
        Err(StoreError::Unsupported {
            what: "session workspace key".to_owned(),
        })
    }

    /// Fork: the session's workspace as its row (or draft) holds it; `None` for an unknown session. Stores without
    /// that read answer `Unsupported`.
    async fn session_workspace(
        &self,
        _session: &SessionId,
    ) -> Result<Option<SessionWorkspace>, StoreError> {
        Err(StoreError::Unsupported {
            what: "session workspace".to_owned(),
        })
    }

    /// Fork (slice 5): the rows of the shared session index a dream's session filter reads (Node `listSessions()`): not deleted and
    /// not purging, of any task type, with their workspace id, directory and incognito profile. Stores without that read answer
    /// `Unsupported`.
    async fn dream_sources(&self) -> Result<Vec<crate::dream::DreamSource>, StoreError> {
        Err(StoreError::Unsupported {
            what: "dream sources".to_owned(),
        })
    }

    /// Fork: the session's execution worktree (`None`: an ordinary session). Stores without the columns answer
    /// `None`: they cannot hold one.
    async fn execution_worktree(
        &self,
        _session: &SessionId,
    ) -> Result<Option<ExecutionWorktree>, StoreError> {
        Ok(None)
    }

    /// Fork: store the session's execution worktree, set once like Node's `coalesce` (a stored value is kept).
    /// `NotFound` without the session row; `Unsupported` when the store has no execution columns, so the
    /// caller never runs a worktree session that would resume in the parent.
    async fn set_execution_worktree(
        &self,
        _session: &SessionId,
        _path: &EnvPath,
        _branch: Option<&str>,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "execution worktree".to_owned(),
        })
    }

    /// Fork: freeze the incognito profile of an existing row that has none yet (a prepared execution worktree, whose
    /// reserved row has no profile; Node `createSessionRecord` freezes it at the activation). Set once like the create
    /// (`fork_incognito` is written only while NULL); a row that already holds this profile is `Ok`, one that holds
    /// another is an error. `NotFound` without the row, `Unsupported` without the column, so the caller never runs a
    /// session it could not freeze.
    async fn set_incognito(
        &self,
        _session: &SessionId,
        _profile: &crate::incognito::IncognitoProfile,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "incognito profile".to_owned(),
        })
    }

    /// Fork: the session's ACP binding (`None` without a row or without the tables).
    async fn acp_binding(
        &self,
        _session: &SessionId,
    ) -> Result<Option<AcpSessionBinding>, StoreError> {
        Ok(None)
    }

    /// Fork: upsert the binding columns; offered options and choices are kept. Pending choices of the same agent
    /// move into the binding's choices; pending choices of another agent are dropped (Node `write`). `Unsupported`
    /// without the tables.
    async fn set_acp_binding(
        &self,
        _session: &SessionId,
        _binding: &AcpSessionBinding,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "ACP session binding".to_owned(),
        })
    }

    /// Fork: delete the binding, its offered options and its choices, and any pending choices (Node `clear`).
    async fn clear_acp_binding(&self, _session: &SessionId) -> Result<(), StoreError> {
        Ok(())
    }

    /// Fork: the session's ACP config state (Node `readConfig`); empty without a binding or pending choices.
    async fn acp_config(&self, _session: &SessionId) -> Result<AcpSessionConfig, StoreError> {
        Ok(AcpSessionConfig::default())
    }

    /// Fork: replace the offered options of an existing binding; a no-op without the row (Node `writeOffered`).
    /// `Unsupported` without the tables.
    async fn set_acp_offered(
        &self,
        _session: &SessionId,
        _offered: &Value,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "ACP session offered options".to_owned(),
        })
    }

    /// Fork: set one chosen config value (Node `writeChoice`). A binding of `agent_id` keeps it in its choices;
    /// without a binding it is a pending choice. `StoreError::Storage` for a binding of another agent;
    /// `Unsupported` without the tables.
    async fn set_acp_choice(
        &self,
        _session: &SessionId,
        _agent_id: &str,
        _config_id: &str,
        _value: &str,
    ) -> Result<(), StoreError> {
        Err(StoreError::Unsupported {
            what: "ACP session choice".to_owned(),
        })
    }
}

/// 一个存储适配器实现的全部会话端口（组装根与 runtime 的 `Ports` 用；各能力只拿自己用的那一个）。node-store 与测试的
/// `MemoryStore` 都实现三个；以后的云端适配器也要实现全部，不会悄悄缺功能。
pub trait Store: SessionStore + LocalSettings + StoreQueries {}

impl<T: SessionStore + LocalSettings + StoreQueries + ?Sized> Store for T {}

/// Artifact 的用途：决定是否进入文件选择器、保留策略（cloud 规则 7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactPurpose {
    ToolOutput,
    Attachment,
    Media,
    Checkpoint,
    Deliverable,
}

/// Artifact 引用（Node `zcode-artifact://<sessionId>/<artifactId>`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub session: SessionId,
    pub id: ArtifactId,
    pub purpose: ArtifactPurpose,
    pub media_type: String,
    pub size: u64,
}

#[async_trait]
pub trait ArtifactStore: Send + Sync {
    /// 先写对象并核验，再返回引用；调用方拿到引用后才能把它提交进会话事实。
    async fn put(
        &self,
        session: &SessionId,
        purpose: ArtifactPurpose,
        media_type: String,
        bytes: Vec<u8>,
    ) -> Result<ArtifactRef, StoreError>;

    async fn get(&self, artifact: &ArtifactRef) -> Result<Vec<u8>, StoreError>;

    /// 按会话与 artifact id 找回完整引用（修复线 F18，docs/specs/rust-cli/tools-files.md §1.4）。模型交回的落盘
    /// 位置 `zcode-artifact://<会话>/<artifact>` 只有这两项；大小、用途与类型由实现方从自己的记录取，内核不凭空
    /// 造引用。读内容仍经 [`Self::get`]（照常核对大小）。找不到时为 `None`。不支持的实现返回 `Unsupported`。
    async fn find(
        &self,
        _session: &SessionId,
        _id: &ArtifactId,
    ) -> Result<Option<ArtifactRef>, StoreError> {
        Err(StoreError::Unsupported {
            what: "artifact lookup by id".to_owned(),
        })
    }

    /// Fork: the local file holding an artifact, for content the model is told to read by path (Node names the file of
    /// written text material, `writeToolResultBinaryArtifact`). `None` when the store keeps no local files.
    fn local_path(&self, _artifact: &ArtifactRef) -> Option<std::path::PathBuf> {
        None
    }
}

/// `Fact::Entry` 的种类（不带 `rust-cli/` 前缀；node-store 写成 `type = rust-cli/<种类>`、键 `<会话>:rust-cli/<种类>:<id>`）。
/// 写的一方（session、agents）与读回的一方（node-store、`SessionStore::entries`）共用这里的名字（F128，审查 X10：以前在
/// session 与 node-store 各写一份）。
///
/// 工作线 F130 删掉 `pending_interaction` 与 `interaction_resolved`：待回答的交互只在会话 actor 的内存里，不再写（库里的旧
/// 记录不读）。
pub mod entry_kinds {
    /// 跨会话收到的消息（docs/specs/rust-cli/cross-session.md §2.2）。
    pub const PEER_MESSAGE: &str = "peer_message";
    /// 跨会话的消息已处理。
    pub const PEER_RESOLVED: &str = "peer_resolved";
    /// 跨会话的回执。
    pub const PEER_RECEIPT: &str = "peer_receipt";
    /// 跨会话的消息或回执已并入对话：与并入的那条消息同一批提交（cross-session.md §2.2，F139）。
    pub const PEER_MERGED: &str = "peer_merged";
    /// 分叉的子代理会话记下父会话（agents）。
    pub const FORK_PARENT: &str = "fork_parent";
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
