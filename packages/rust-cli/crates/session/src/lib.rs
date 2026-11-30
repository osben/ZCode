//! 会话 actor：一个会话的状态的唯一 owner（docs/specs/rust-cli/README.md §3、§8）。
//!
//! 接收命令（按 CommandId 幂等）、排队、驱动主循环、把主循环事件转成持久事实（先提交再发事件）、
//! 给事件分配 seq。前端只经 [`SessionHandle`] 访问。
//!
//! 已实现：回合、排队、中断、切换模型与模式、主循环的提交屏障（[`sink`]）、待回答的交互
//! （只在内存，工作线 F130）；会话侧 hooks、文件 checkpoint、rewind、fork 与中断后续跑
//! （docs/specs/rust-cli/session-lifecycle.md）。

mod actor;
mod agent_signals;
mod browser_turn;
// Fork: specs/fork-rust-node-helper.md F3.
mod app_tool_context;
mod append;
mod automatic_turn;
mod bash;
mod checkpoints;
mod child_live;
mod closing;
mod commit;
mod compact;
mod cron;
mod detached;
mod dream;
mod duration;
mod extraction;
mod fork;
mod fork_input;
mod goal;
mod goal_desktop;
mod goal_verify;
mod goal_verify_text;
#[cfg(test)]
mod hook_rows_tests;
mod hooks;
mod inbox;
mod input;
mod input_ledger;
#[cfg(test)]
mod input_tests;
mod lane;
mod launch;
mod local_record;
mod log;
mod loop_fold;
mod loop_tick;
mod mark;
#[cfg(test)]
mod metering_tests;
mod mode;
mod monitors;
mod notices;
mod off_peak_shells;
mod peer_receipts;
mod peer_restore;
mod peers;
mod rename;
mod rename_text;
mod resume;
mod resume_sentinel;
mod rewind;
mod rewind_machines;
mod rewind_plan;
mod rules;
mod sampling;
mod sink;
mod slash;
mod steering;
mod tasks;
#[cfg(test)]
mod test_support;
mod title;
mod title_model;
mod title_parse;
mod turn;
mod turn_files;
mod watched;
mod workspace;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use rust_cli_base::{Spawner, Task};
use rust_cli_kernel_api::agents::AgentSignals;
use rust_cli_kernel_api::clock::{Clock, Ids};
use rust_cli_kernel_api::env::Operations;
use rust_cli_kernel_api::ids::{MessageId, SessionId};
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::model::{ModelPort, ModelSelection};
use rust_cli_kernel_api::orchestration::{Compactor, HookRunner, QueryRunner};
use rust_cli_kernel_api::session_api::{
    Ack, CommandEnvelope, EndReason, KernelError, KernelEvent, RewindOption, RewindPreview,
    SequencedEvent, SessionHandle, SessionView, StartSource,
};
use rust_cli_kernel_api::store::{ArtifactStore, SessionMeta, SessionStore, WorkspaceCheckpoint};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::actor::{Actor, Request};
pub use crate::automatic_turn::automatic_turn_subject;
pub use crate::detached::DetachedAsks;
use crate::log::EventLog;
pub use crate::peers::PeerDeps;
pub use crate::title_model::TitleModel;

/// 命令队列的缓冲；满了时发送方等待。
const REQUESTS: usize = 64;

/// 会话 actor 依赖的能力。
#[derive(Clone)]
pub struct SessionDeps {
    pub store: Arc<dyn SessionStore>,
    pub ids: Arc<dyn Ids>,
    pub runner: Arc<dyn QueryRunner>,
    /// 手动压缩（`Command::Compact`，docs/specs/rust-cli/compact.md §4.2）。
    pub compactor: Arc<dyn Compactor>,
    /// 执行环境的注册表（R3，remote-exec.md §20.7）：会话在它的主 env 上（订阅后台命令的终态通知、查询后台工作，
    /// docs/specs/rust-cli/query.md §5；shell 当前目录、代码回退，§15.8.1），斜杠命令的工具上下文带它的 controller 服务；
    /// 远端机器上的后台通知、Monitor、代码回退与会话关闭经它找到那台机器。工作线 F131：以前另存一份主 env 与 controller
    /// 的服务，与注册表给的是同一份。
    pub machines: Arc<dyn rust_cli_kernel_api::env_registry::EnvironmentRegistry>,
    /// 每次提问最多几轮（`--max-turns`）。
    pub max_turns: Option<u32>,
    /// 子代理的信号：后台子代理的终态通知、任务清单变化（docs/specs/rust-cli/agents.md §5）。
    pub agents: Arc<dyn AgentSignals>,
    /// 会话内定时任务的唤醒与到期任务（docs/specs/rust-cli/tools-more.md §10.4）；`-p` 是 `NoCron`。
    pub cron: Arc<dyn rust_cli_kernel_api::cron::CronSignals>,
    /// 会话侧 hooks（UserPromptSubmit、SessionStart、SessionEnd、Notification）。
    pub hooks: Arc<dyn HookRunner>,
    /// 用户输入的斜杠命令（skill 的用户调用，docs/specs/rust-cli/ext.md §2.7）：回合任务先展开再跑 UPS。
    pub commands: Arc<dyn rust_cli_kernel_api::user_command::UserCommands>,
    /// 用户输入的 `@` 提及与 bash 模式（docs/specs/rust-cli/tui-input.md §1.1、§2.2）：回合任务在斜杠展开之后调用。
    pub inputs: Arc<dyn rust_cli_kernel_api::user_input::UserInputs>,
    /// checkpoint 的 artifact（rewind 读回写入前后的内容）。
    pub artifacts: Arc<dyn ArtifactStore>,
    /// fork 出的会话的创建时间；会话标题请求的用量计时（工作线 F73）。
    pub clock: Arc<dyn Clock>,
    /// 操作上下文的工厂（执行环境的当前实例 + `ids`；回退事务、停任务、停 monitor、`!` 命令，F134：以前另带一个
    /// `generation`）。
    pub operations: Operations,
    /// 会话自己的任务作用域：actor 与主循环都在这里启动。
    pub spawner: Spawner,
    /// 关闭任务的作用域（内核的根作用域，session-lifecycle.md §3.3.1）：关闭不依赖调用方的 future；会话自己的作用域
    /// 在关闭的最后一步释放，关闭任务不能在里面跑。
    pub closing: Spawner,
    /// 会话标题的生成（交互形态才有；`-p` 为 None，docs/specs/rust-cli/titles.md §2）。
    pub titles: Option<TitleModel>,
    /// 会话 actor 自己发的旁路请求用的模型端口（不带参数的 `/rename` 起名，titles.md §8；`-p` 也有）。
    pub side_model: Arc<dyn ModelPort>,
    /// 关闭之后由组装方释放的按会话状态（session-lifecycle.md §3.3）。
    pub released: Arc<dyn Released>,
    /// `/cd` 的说明里新目录的规则文件（tui-manage.md §7.1）：actor 用自己的活动历史调用。
    pub directory_rules: Arc<dyn rust_cli_kernel_api::orchestration::DirectoryRules>,
    /// 本机跨会话通信（docs/specs/rust-cli/cross-session.md §2.4）。
    pub peers: PeerDeps,
    /// The per-session composition store (kernel-api `context_composition`): a model change drops the session's record.
    pub compositions: Arc<rust_cli_kernel_api::context_composition::CompositionStore>,
    /// 父会话关闭之后旧会话的询问入口（进程级，agents.md §4.1.2，工作线 F72）；没有时那些询问按会话已关闭失败。
    pub detached: Option<Arc<DetachedAsks>>,
    /// Fork: queued inputs are not merged into one turn; each runs as its own turn, like the Node desktop agent
    /// (its queue drains one item per turn), and a batch of task notifications that opens a turn is one user
    /// message with a text block per notification, as Node stores it. The app-server turns it on.
    pub one_input_per_turn: bool,
    /// Fork (slice 3 layer B): the Host's off-peak port. A notification turn whose notices came from an off-peak run's
    /// work asks it for the run's model and ticket ([`rust_cli_kernel_api::off_peak::OffPeakPort::bind_notice_turn`]).
    /// None outside the desktop Host.
    pub off_peak: Option<Arc<dyn rust_cli_kernel_api::off_peak::OffPeakPort>>,
    /// Fork: goals run like the Node desktop agent: Node's continuation prompt, pause and resume,
    /// and `KernelEvent::GoalChanged` for the App's goal panel. The app-server turns it on.
    pub desktop_goals: bool,
    /// Fork: `/fork` (`forkAssistant`) from a completed turn is accepted while a later turn runs, like the Node
    /// desktop agent; the copy stops at that turn, so the running turn and the queue stay in the parent. The
    /// app-server turns it on.
    pub fork_while_running: bool,
    /// Fork: a failed main-loop turn holds the queued inputs instead of starting the next one, like the Node
    /// desktop agent (`queueAutoDrain = false` on a turn error; specs/fork-rust-agent-parity.md). The app-server
    /// turns it on.
    pub error_holds_queue: bool,
    /// Fork: a SessionStart hook's `session_title` retitles the session and its `initial_user_message` is queued as
    /// the session's first input (the TUI and `-p`). The Node desktop agent reads neither (its SessionStart output
    /// reads only `additionalContext`), so the app-server turns this off: the prewarm keeps no conversation and the
    /// first input titles it.
    pub session_start_extras: bool,
    /// Fork: a typed `/compact [instructions]` human text input runs the manual compaction instead of a model turn,
    /// like the Node desktop agent (`parseCompactCommand`, specs/fork-rust-agent-parity.md HK-UP-01 item 2). The
    /// app-server turns it on; the TUI runs `/compact` as its own slash command and `-p` sends the text as typed.
    pub typed_compact: bool,
    /// Fork: a human turn's UserPromptSubmit dispatch reports its hook runs (`KernelEvent::HookInvocation`), and a
    /// blocked prompt is shown (`KernelEvent::PromptBlocked`) and completes as a success, like the Node desktop agent
    /// (specs/fork-rust-agent-parity.md HK-UP-01). The app-server turns it on; the TUI and `-p` keep the failed turn.
    pub hook_rows: bool,
    /// Fork (specs/fork-rust-project-memory.md, slice 4): the project memory agent whose extraction the actor starts after a
    /// successful turn. The app-server gives one where project memory may exist; None (the TUI, `-p`) never extracts.
    pub memory_agents: Option<Arc<dyn rust_cli_kernel_api::memory_agent::ProjectMemoryAgents>>,
}

/// 会话关闭的收尾（docs/specs/rust-cli/session-lifecycle.md §3.3、§3.3.1）：每个会话的关闭任务各调用一次。
pub trait Released: Send + Sync {
    /// 关闭任务的第一步（早于 SessionEnd）：组装方把会话表里的条目标成“关闭中”，之后打开同一个会话的调用等关闭走完。
    fn closing(&self, _session: &SessionId) {}

    /// 关闭任务的最后一步（actor 退出、执行环境与定时任务释放之后）：组装方（runtime）清掉各能力按会话保存的表，
    /// 最后把会话移出会话表、释放它的任务作用域。
    fn released(&self, session: &SessionId);
}

/// 没有按会话的表要释放（测试与嵌入）。
pub struct NothingToRelease;

impl Released for NothingToRelease {
    fn released(&self, _session: &SessionId) {}
}

/// 打开会话时的状态（新建或冷加载）。
pub struct SessionState {
    pub meta: SessionMeta,
    pub messages: Vec<Message>,
    /// 只供显示的、最后一个压缩点之前的消息（冷加载的 `LoadedSession.earlier`，工作线 F102）；新建的会话为空。
    pub earlier: Vec<Message>,
    /// Fork: [`rust_cli_kernel_api::store::LoadedSession::preserved_usage`]; empty for a new session.
    pub preserved_usage: Vec<(MessageId, rust_cli_kernel_api::message::Usage)>,
    pub selection: ModelSelection,
    /// 执行状态（权限模式 × plan 开关，修复线 F20）；旧的单值模式经 `From<PermissionMode>`（`Plan` 是 plan 开）。
    pub mode: rust_cli_kernel_api::permission::ExecutionState,
    /// 还没有被代码回退撤销的 checkpoint（冷加载的 `LoadedSession.checkpoints`）。
    pub checkpoints: Vec<WorkspaceCheckpoint>,
    /// SessionStart hook 的来源（session-lifecycle.md §3.2）。
    pub start: StartSource,
    /// Fork: SessionStart waits for `Command::SetExecutionRoot` (a prepared execution worktree, created or reopened
    /// before its activation), so the hook runs in the worktree, as Node starts the runtime there
    /// (specs/fork-rust-agent-parity.md "Execution worktree").
    pub start_held: bool,
    /// Fork: the root is the session's execution worktree (created there, reopened there, or moved there by
    /// `Command::SetExecutionRoot`): a root that is gone refuses the workspace tools, and the model is told
    /// ([`RunView::execution_worktree`]).
    pub execution_worktree: Option<rust_cli_kernel_api::session_ops::ExecutionWorktreeFact>,
    /// 当前轮（冷加载的 `LoadedSession.turn`；新建的会话没有）。
    pub turn: Option<rust_cli_kernel_api::store::TurnAnchor>,
    /// 当前轮以错误结束（冷加载的 `LoadedSession.last_turn_failed`）：续写时不补 assistant（session-lifecycle.md
    /// §6.3.1）。
    pub last_turn_failed: bool,
    /// Fork: the command that submitted each typed user message (cold load: `LoadedSession.commands`).
    pub commands: std::collections::BTreeMap<
        rust_cli_kernel_api::ids::MessageId,
        rust_cli_kernel_api::ids::CommandId,
    >,
    /// Fork (node_desktop): the live run of the subagent this child session belongs to, taken before the cold load
    /// (crate::child_live). None for every other session.
    pub child_live: Option<rust_cli_kernel_api::agents::ChildLiveFeed>,
    /// Fork: the stored title is still automatic (cold load: `LoadedSession.title_pending`; a new session: true).
    pub title_pending: bool,
    /// Fork: where the title came from (cold load: `LoadedSession.title_source`; a new session: `None`, derived from
    /// the title).
    pub title_source: Option<rust_cli_kernel_api::title::Source>,
    /// Fork (B3): the last permission mode grant (cold load: `LoadedSession.permission_grant`; a new session: none).
    pub permission_grant: Option<String>,
    /// Fork (desktop App): the stored goal row (cold load: `LoadedSession.goal_target`; a new session: none).
    pub goal_target: Option<rust_cli_kernel_api::goal::GoalState>,
    /// Fork (desktop App): the stored goal verification steps (`LoadedSession.goal_verifications`).
    pub goal_verifications: Vec<rust_cli_kernel_api::goal::RecordedVerification>,
    /// Fork: the model of each assistant message (cold load: `LoadedSession.message_models`).
    pub message_models:
        std::collections::BTreeMap<rust_cli_kernel_api::ids::MessageId, ModelSelection>,
    /// Fork (9.62): the stored result display of each completed call (cold load: `LoadedSession.tool_displays`).
    pub tool_displays:
        std::collections::BTreeMap<rust_cli_kernel_api::ids::ToolUseId, serde_json::Value>,
    /// Fork: the stored like and pin of each message (cold load: `LoadedSession.marks`).
    pub marks: std::collections::BTreeMap<
        rust_cli_kernel_api::ids::MessageId,
        rust_cli_kernel_api::message_mark::Marks,
    >,
}

impl SessionState {
    /// 新建的会话（还没有历史）。
    pub fn created(
        meta: SessionMeta,
        selection: ModelSelection,
        mode: rust_cli_kernel_api::permission::ExecutionState,
        start: StartSource,
    ) -> Self {
        Self {
            meta,
            messages: Vec::new(),
            earlier: Vec::new(),
            preserved_usage: Vec::new(),
            selection,
            mode,
            checkpoints: Vec::new(),
            start,
            start_held: false,
            execution_worktree: None,
            turn: None,
            last_turn_failed: false,
            commands: Default::default(),
            child_live: None,
            title_pending: true,
            title_source: None,
            permission_grant: None,
            goal_target: None,
            goal_verifications: Vec::new(),
            message_models: Default::default(),
            tool_displays: Default::default(),
            marks: Default::default(),
        }
    }

    /// 冷加载的会话（工作线 F130，审查 C10：冷加载的恢复在会话这一侧只有这一个入口，以前由 runtime 逐个字段拼）：库里
    /// 没有执行状态时用 `mode`（新会话的缺省）。模型选择只认库里存的：没有时是空选择，不拿新会话的缺省补——Node
    /// `resolveInitialRegistrySelection` 的 resume 分支（"Restoring history does not start execution: an invalid or
    /// missing selection remains unbound and must not be filled from the configured default"），残缺/缺失的历史选择照原样
    /// 投影，用户重选后才执行。续跑时要补的消息、定时任务与目标的恢复在 [`Session::spawn`] 里按 [`Opened::Loaded`] 做。
    pub fn from_loaded(
        loaded: rust_cli_kernel_api::store::LoadedSession,
        mode: rust_cli_kernel_api::permission::PermissionMode,
        start: StartSource,
    ) -> Self {
        Self {
            meta: loaded.meta,
            messages: loaded.messages,
            earlier: loaded.earlier,
            preserved_usage: loaded.preserved_usage,
            commands: loaded.commands,
            selection: loaded
                .model
                .unwrap_or_else(rust_cli_kernel_api::default_model::unselected),
            mode: loaded.mode.map_or_else(
                || mode.into(),
                |stored| {
                    rust_cli_kernel_api::permission::ExecutionState::from_parts(stored, loaded.plan)
                },
            ),
            checkpoints: loaded.checkpoints,
            start,
            start_held: false,
            execution_worktree: loaded.execution_worktree,
            turn: loaded.turn,
            last_turn_failed: loaded.last_turn_failed,
            child_live: None,
            title_pending: loaded.title_pending,
            title_source: loaded.title_source,
            permission_grant: loaded.permission_grant,
            goal_target: loaded.goal_target,
            goal_verifications: loaded.goal_verifications,
            message_models: loaded.message_models,
            tool_displays: loaded.tool_displays,
            marks: loaded.marks,
        }
    }
}

/// 会话是新建的还是从存储加载的；新建时发出 `SessionCreated`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    Created,
    Loaded,
}

pub struct Session {
    id: SessionId,
    requests: mpsc::Sender<Request>,
    log: Arc<EventLog>,
    deps: SessionDeps,
    /// 每台远端机器上一份的后台命令（远端执行 F96，remote-exec.md §23.3）：快照的唯一 owner 是会话；重连中的机器用它。
    last_remote: tasks::LastSeen,
    /// 关闭的进度（[`closing`]）：None 还没关；Some 关闭任务已经起了，令牌在它结束时取消。
    closing: Mutex<Option<CancellationToken>>,
    _actor: Task<Option<()>>,
}

impl Session {
    pub fn spawn(deps: SessionDeps, mut state: SessionState, opened: Opened) -> Self {
        let id = state.meta.id.clone();
        let log = Arc::new(EventLog::new());
        let mut pending = Vec::new();
        match opened {
            Opened::Created => {
                log.append(KernelEvent::SessionCreated {
                    meta: state.meta.clone(),
                });
            }
            // 中断后续跑：末尾没有结果的调用补中断结果、更早的去掉 tool_use 块（session-lifecycle.md §6.3，工作线
            // F81）；最后一条 user 消息没有回答时补一条 assistant（§6.3.1）。补的消息由 actor 随第一批带消息的提交
            // 落库（工作线 F77），会话里切过去时由 `Command::StoreResumeSentinel` 马上落库（F79）。
            // Fork: a subagent's child session opened while its run is live (session crate `child_live`) ends on
            // the run's own unanswered input; the run stores its reply, so nothing is repaired or added.
            Opened::Loaded if child_live::running(state.child_live.as_ref()) => {}
            Opened::Loaded => {
                let ids = deps.ids.clone();
                let (messages, results) =
                    resume::settle(std::mem::take(&mut state.messages), || ids.message());
                state.messages = messages;
                pending = results;
                pending.extend(resume_sentinel::insert(
                    &mut state.messages,
                    state.last_turn_failed,
                    || ids.message(),
                ));
            }
        }
        let (requests, receiver) = mpsc::channel(REQUESTS);
        let spawner = deps.spawner.clone();
        // 从存储打开的会话：进入循环之前先让任务表从活动历史复原会话任务（tools-more.md
        // §18.2），第一次 `take_due` 时任务表已就绪。新建的会话没有历史，不调。
        let resume = (opened == Opened::Loaded).then(|| state.messages.clone());
        let cron = deps.cron.clone();
        let session = id.clone();
        let actor = Actor::new(
            deps.clone(),
            log.clone(),
            state,
            requests.downgrade(),
            pending,
        );
        let task = spawner.spawn_resident("session-actor", async move {
            if let Some(history) = resume {
                cron.resume(&session, &history).await;
            }
            actor.run(receiver).await
        });
        Self {
            id,
            requests,
            log,
            deps,
            last_remote: tasks::LastSeen::default(),
            closing: Mutex::default(),
            _actor: task,
        }
    }

    async fn ask<T>(
        &self,
        request: impl FnOnce(oneshot::Sender<T>) -> Request,
    ) -> Result<T, KernelError> {
        closing::ask(&self.requests, request).await
    }

    /// Fork (9.35): the session-level ask entry of this open session, for a workflow run's actors. Its asks are not part of
    /// a turn: they wait on the session's user, and a close moves them to the process's detached entry (as an App call's asks do).
    pub fn session_asks(&self) -> Arc<dyn rust_cli_kernel_api::orchestration::Interactions> {
        Arc::new(sink::SessionAsks::new(
            self.requests.downgrade(),
            self.id.clone(),
            self.deps.detached.clone(),
        ))
    }

    /// Fork: the tool context an MCP App call is authorized with outside any turn (specs/fork-rust-node-helper.md F3,
    /// `helper/authorizeAppTool`). Its prompt is a session-level ask that `cancel` withdraws; a closed session fails.
    pub async fn app_tool_context(
        &self,
        tool_use: rust_cli_kernel_api::ids::ToolUseId,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<rust_cli_kernel_api::tool::ToolUseContext, KernelError> {
        self.ask(|reply| Request::AppToolContext {
            tool_use,
            cancel,
            reply,
        })
        .await
    }
}

fn closed() -> KernelError {
    KernelError::Failed {
        message: "the session is closed".to_owned(),
    }
}

#[async_trait]
impl SessionHandle for Session {
    fn id(&self) -> &SessionId {
        &self.id
    }

    async fn send(&self, envelope: CommandEnvelope) -> Ack {
        let (reply, answer) = oneshot::channel();
        if self
            .requests
            .send(Request::Command { envelope, reply })
            .await
            .is_err()
        {
            return Ack::Rejected {
                reason: closed().to_string(),
            };
        }
        answer.await.unwrap_or_else(|_| Ack::Rejected {
            reason: closed().to_string(),
        })
    }

    fn subscribe(&self, after: Option<u64>) -> BoxStream<'static, SequencedEvent> {
        self.log.subscribe(after)
    }

    async fn view(&self) -> Result<SessionView, KernelError> {
        self.ask(|reply| Request::View { reply }).await
    }

    async fn busy(&self) -> Result<bool, KernelError> {
        self.ask(|reply| Request::Busy { reply }).await
    }

    /// SessionEnd 在关闭任务里跑（hook 只读 meta），不占用 actor（spec §3.3）。之后关闭 actor、释放执行环境
    /// 与定时任务、交组装方释放按会话的表；只关一次，关闭任务不依赖调用方（[`closing`]，§3.3.1）。
    ///
    /// 修复（R1-1）：以前这里只跑 SessionEnd 与 `cron.session_closed`，actor 一直活着（内核的会话表持有句柄）：
    /// `/clear`、`/resume`、fork 之后旧会话收到后台通知就在用户看不到的地方自己开回合，按会话的表与 EventLog 不释放，
    /// `Commands::close_session` 没有调用方，再打开同一会话拿到旧 actor、不跑 SessionStart。现在：前台工作
    /// 中止，后台工作保留（`/clear`、`/resume` 不 `forget`），actor 退出，组装方把会话移出会话表。
    async fn close(&self, reason: EndReason) -> Vec<String> {
        closing::close(self, reason).await
    }

    /// actor 给出可选消息与 checkpoint 的快照；读 artifact 算统计在调用方的任务里做。
    async fn rewind_options(&self) -> Result<Vec<RewindOption>, KernelError> {
        let snapshot = self.ask(|reply| Request::RewindOptions { reply }).await?;
        Ok(rewind::options(self.deps.artifacts.as_ref(), snapshot).await)
    }

    /// Fork: what a code rewind to `target` would restore and which files conflicts block, computed
    /// without changing anything (Node's file rewind preview): the actor picks the same machine
    /// groups the rewind would run; artifact reads and the hash check run in the caller's task,
    /// and every prepared token is released without applying.
    async fn rewind_preview(&self, target: &MessageId) -> Result<RewindPreview, KernelError> {
        let snapshot = self
            .ask(|reply| Request::RewindPreview {
                target: target.clone(),
                reply,
            })
            .await?
            .map_err(|reason| KernelError::Failed { message: reason })?;
        rewind::preview(self.deps.artifacts.as_ref(), snapshot)
            .await
            .map_err(|reason| KernelError::Failed { message: reason })
    }

    /// Fork: the files the turn opened by `turn_input` changed (Node `v4/conversation/fileChanges`):
    /// the actor picks the turn's unrestored checkpoints; the artifact reads and the per-path
    /// summary run in the caller's task.
    async fn turn_file_changes(
        &self,
        turn_input: &MessageId,
    ) -> Result<rust_cli_kernel_api::session_api::TurnFileChanges, KernelError> {
        let snapshot = self
            .ask(|reply| Request::TurnFileChanges {
                turn_input: turn_input.clone(),
                reply,
            })
            .await?
            .map_err(|reason| KernelError::Failed { message: reason })?;
        Ok(turn_files::changes(self.deps.artifacts.as_ref(), snapshot).await)
    }

    /// Fork: what restoring only that turn's own checkpoints would do (Node
    /// `v4/conversation/fileRewindPreview`), computed without changing anything.
    async fn turn_rewind_preview(
        &self,
        turn_input: &MessageId,
    ) -> Result<RewindPreview, KernelError> {
        let snapshot = self
            .ask(|reply| Request::TurnRewindPreview {
                turn_input: turn_input.clone(),
                reply,
            })
            .await?
            .map_err(|reason| KernelError::Failed { message: reason })?;
        rewind::preview(self.deps.artifacts.as_ref(), snapshot)
            .await
            .map_err(|reason| KernelError::Failed { message: reason })
    }

    async fn goal(&self) -> Result<rust_cli_kernel_api::goal::GoalView, KernelError> {
        self.ask(|reply| Request::Goal { reply }).await
    }

    /// 后台任务的事实不在 actor 里（执行环境的账本与 agents）：取 meta 后在调用方的任务里汇总
    /// （docs/specs/rust-cli/tui-display.md §3.1）。
    async fn background_tasks(
        &self,
    ) -> Result<Vec<rust_cli_kernel_api::manage::BackgroundEntry>, KernelError> {
        let meta = self.ask(|reply| Request::Meta { reply }).await?;
        Ok(
            tasks::background_entries(&self.deps, &self.last_remote, &meta.workspace, &meta.id)
                .await,
        )
    }

    /// 子代理的事实在 agents 里（tui-panels.md §1）：不经 actor，直接转给它，按这个顶层会话过滤。
    async fn subagents(
        &self,
    ) -> Result<Vec<rust_cli_kernel_api::panels::SubagentEntry>, KernelError> {
        Ok(self.deps.agents.subagents(&self.id).await)
    }

    /// Fork (9.55): a change of the subagents or of the session's workflow runs, so `/tasks` re-reads both.
    fn subagent_changes(&self) -> BoxStream<'static, ()> {
        match self.deps.agents.workflow_changes(&self.id) {
            Some(runs) => {
                futures_util::stream::select(self.deps.agents.subagent_changes(), runs).boxed()
            }
            None => self.deps.agents.subagent_changes(),
        }
    }

    fn child_run(&self, child: &SessionId) -> Option<rust_cli_kernel_api::agents::ChildLiveFeed> {
        self.deps.agents.child_run(child)
    }

    /// The run's subagents (agents) and its background commands (the actor's tags and the shell ledger), read in this
    /// order and before the caller's busy answer.
    async fn off_peak_work(
        &self,
        execution: &str,
    ) -> rust_cli_kernel_api::agents::OffPeakAgentWork {
        let agents = self.deps.agents.off_peak_work(&self.id, execution).await;
        let shells = self
            .ask(|reply| Request::OffPeakShells {
                execution: execution.to_owned(),
                reply,
            })
            .await
            .unwrap_or_default();
        rust_cli_kernel_api::agents::OffPeakAgentWork {
            running: agents.running || shells.running,
            notifying: agents.notifying || shells.notifying,
        }
    }

    async fn off_peak_cancel(&self, execution: &str) {
        let _ = self
            .ask(|reply| Request::OffPeakCancel {
                execution: execution.to_owned(),
                reply,
            })
            .await;
        if let Ok(meta) = self.ask(|reply| Request::Meta { reply }).await {
            let context = self.deps.operations.next(
                meta.workspace.environment.clone(),
                rust_cli_kernel_api::env::Origin::User {
                    session: Some(self.id.clone()),
                },
            );
            self.deps
                .agents
                .off_peak_stop(&self.id, execution, context)
                .await;
        }
    }

    /// 子代理列表与后台任务的同一份快照（修复线 F34，tui-panels.md §0）：actor 只给出工作区，命令与子代理在调用方的
    /// 任务里取，一次回执。
    async fn tasks_snapshot(
        &self,
    ) -> Result<rust_cli_kernel_api::panels::TasksSnapshot, KernelError> {
        let meta = self.ask(|reply| Request::Meta { reply }).await?;
        Ok(tasks::snapshot(&self.deps, &self.last_remote, &meta.workspace, &meta.id).await)
    }

    async fn subagent_view(
        &self,
        agent: &rust_cli_kernel_api::ids::AgentId,
    ) -> Result<SessionView, KernelError> {
        self.deps.agents.subagent_view(&self.id, agent).await
    }

    /// Shell 详情：与 `background_tasks` 同一份账本与输出文件（tui-panels.md §3.3）。
    async fn shell_detail(
        &self,
        task: &str,
    ) -> Result<Option<rust_cli_kernel_api::panels::ShellDetail>, KernelError> {
        let meta = self.ask(|reply| Request::Meta { reply }).await?;
        Ok(tasks::shell_detail(&self.deps, &meta.workspace, &meta.id, task).await)
    }

    async fn background_bash_output(
        &self,
        task: &str,
    ) -> Result<Option<rust_cli_kernel_api::panels::BashOutputRead>, KernelError> {
        let meta = self.ask(|reply| Request::Meta { reply }).await?;
        Ok(tasks::bash_output(&self.deps, &meta.workspace, &meta.id, task).await)
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "composition_tests.rs"]
mod composition_tests;
#[cfg(test)]
#[path = "machines_tests.rs"]
mod machines_tests;
#[cfg(test)]
#[path = "start_busy_tests.rs"]
mod start_busy_tests;
