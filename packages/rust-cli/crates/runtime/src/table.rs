//! 会话表（docs/specs/rust-cli/session-lifecycle.md §3.3.1）：这个进程里每个会话归谁的唯一来源。
//!
//! 每个会话 ID 至多一个条目，条目是一个状态机：（没有）→ Loading → Open → Closing →（没有）。每次转移都在表的锁里
//! 一步完成；Loading / Closing 带一个丢弃即取消的令牌，等它的调用在锁里取令牌、放锁后等它取消，醒来重新看表。
//!
//! 修复（F33）：以前表里只有打开着的句柄，关闭一直到最后一步才移出它。`/clear` 在后台关旧会话、不等，紧接着
//! `/resume` 选回这个会话时，`open_session_as` 从表里拿到正在关闭的旧句柄（actor 已退出），界面写
//! `the session is closed`。现在关闭第一步就把条目标成 Closing，打开同一个会话等它移出再冷加载；并发的打开也不再
//! 各自冷加载（Loading）。

use rust_cli_base::sync::LockUnpoisoned;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use rust_cli_base::TaskScope;
use rust_cli_context::PromptAssembler;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::machine::Files;
use rust_cli_kernel_api::permission::ProjectRules;
use rust_cli_kernel_api::store::{LoadedSession, RuntimePresence};
use rust_cli_policy::PolicyGate;
use rust_cli_session::{Opened, Session, SessionDeps, SessionState};
use rust_cli_workflow::residency::{CloseTicket, SessionResidency};
use tokio_util::sync::CancellationToken;

use crate::LocalKernel;

/// 打开着的会话：句柄与它的任务作用域（释放时中止它的 actor 与主循环）。
pub(crate) struct Open {
    pub(crate) session: Arc<Session>,
    _scope: TaskScope,
    /// Fork: this process's row in Node's `session_runtime_presence` (specs/fork-rust-agent-parity.md "Session
    /// runtime presence on the shared database"). It stays through Closing and is released when the slot leaves the
    /// table, after the actor exited, and when the table drops with the kernel.
    _presence: RuntimePresence,
}

/// 条目换掉时唤醒等它的调用：丢弃即取消。
pub(crate) struct Changing(CancellationToken);

impl Changing {
    fn new() -> Self {
        Self(CancellationToken::new())
    }
}

impl Drop for Changing {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// 会话表的一个条目。
pub(crate) enum Slot {
    /// 一个调用在冷加载（[`Loading`]）；其余的打开等它换掉。
    Loading(Changing),
    Open(Open),
    /// 关闭任务在跑；它的最后一步（[`Closer`] 的 `released`）移出条目。`_open` 留着作用域，移出时才释放。
    Closing {
        _open: Open,
        changing: Changing,
    },
}

impl Slot {
    /// 打开着的句柄；加载中、关闭中的没有。
    pub(crate) fn open(&self) -> Option<&Arc<Session>> {
        match self {
            Self::Open(open) => Some(&open.session),
            Self::Loading(_) | Self::Closing { .. } => None,
        }
    }
}

pub(crate) type OpenSessions = Arc<Mutex<HashMap<SessionId, Slot>>>;

fn lock(sessions: &Mutex<HashMap<SessionId, Slot>>) -> MutexGuard<'_, HashMap<SessionId, Slot>> {
    sessions.lock_unpoisoned()
}

/// 看表的结果。
enum Seen {
    Open(Arc<Session>),
    Absent,
    /// 加载中或关闭中：等这个令牌取消（条目被换掉或移出）再看。
    Wait(CancellationToken),
}

fn look(sessions: &HashMap<SessionId, Slot>, id: &SessionId) -> Seen {
    match sessions.get(id) {
        None => Seen::Absent,
        Some(Slot::Open(open)) => Seen::Open(open.session.clone()),
        Some(Slot::Loading(changing) | Slot::Closing { changing, .. }) => {
            Seen::Wait(changing.0.clone())
        }
    }
}

/// `open_session_as` 的第一步的结果。
pub(crate) enum Claim<'a> {
    Open(Arc<Session>),
    /// 这个调用登记了 Loading，由它冷加载。
    Load(Loading<'a>),
}

/// 冷加载的占位：加载失败或调用被丢下时移出 Loading，等它的调用醒来自己再试。加载成功时 [`LocalKernel::start`]
/// 已经把它换成 Open，这里不动。
pub(crate) struct Loading<'a> {
    sessions: &'a OpenSessions,
    id: SessionId,
}

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        let mut sessions = lock(self.sessions);
        if matches!(sessions.get(&self.id), Some(Slot::Loading(_))) {
            sessions.remove(&self.id);
        }
    }
}

/// 会话之外、各能力按会话保存的状态（工作线 F130，审查 C10）：冷加载时恢复（[`Self::restored`]）与关闭时释放
/// （[`Self::released`]）都在这里列一次，加一种按会话的表只改这一处。
pub(crate) struct SessionScoped {
    /// 规则文件缓存与 nested memory 的已读记录（`/clear` 清掉，resume 从历史重建）。
    pub(crate) context: Arc<PromptAssembler>,
    /// “先读后改”记录（tools-files.md §4）。
    pub(crate) read_files: Arc<rust_cli_tools::ReadFileState>,
    pub(crate) worktrees: Arc<rust_cli_tools::WorktreeBoard>,
    /// 判决链里 Node 群协作会话的规则（修复线 F2）。
    pub(crate) gate: Arc<PolicyGate>,
    /// WaitForMcpServers 的 declared 按会话记，会话关闭时清掉（ext.md §3.8、D34）。
    pub(crate) mcp: Arc<rust_cli_ext::McpManager>,
    /// Fork: a session close releases the workspace MCP group it holds (specs/fork-rust-workspace-plugins-mcp.md,
    /// "As built: a session keeps its group").
    pub(crate) workspace_layer: Arc<rust_cli_ext::WorkspaceLayer>,
    /// Fork: the agents' notice forwarders follow a session's close (specs/fork-rust-agent-parity.md, "After a
    /// restart, and on a remote executor").
    pub(crate) agents: Arc<dyn rust_cli_kernel_api::agents::AgentSignals>,
    /// Fork: a session close releases its ACP agent process (specs/fork-rust-agent-parity.md "ACP external agents").
    pub(crate) acp: Option<crate::acp::AcpRelease>,
    /// Fork: a session close drops its Host subagent snapshot and gate (specs/fork-rust-subagent-runtime-config.md
    /// rule 11).
    pub(crate) agent_catalog: Arc<rust_cli_agents::AgentCatalog>,
    /// The session's last measured request (the kernel's composition store). A closed session's record is dropped.
    pub(crate) compositions: Arc<rust_cli_kernel_api::context_composition::CompositionStore>,
    /// Fork: the off-peak tools' per-session decision lives as long as the session's runtime (Node injects the port
    /// when a runtime is created), so a close drops it.
    pub(crate) off_peak: Arc<rust_cli_tools::OffPeakDecisions>,
    /// Fork: a session close drops its Host tool-search mode (specs/fork-rust-tool-search-mode.md).
    pub(crate) tool_search_modes:
        Option<Arc<rust_cli_kernel_api::tool_search_mode::ToolSearchModes>>,
    /// Fork: a session close drops its Host memory switch (specs/fork-rust-project-memory.md, slice 1).
    pub(crate) project_memory: Option<Arc<rust_cli_kernel_api::project_memory::ProjectMemoryGates>>,
    /// Fork: a session close drops its memory directory for Write and Edit (specs/fork-rust-project-memory.md, slice 3).
    pub(crate) memory_files: Option<Arc<rust_cli_kernel_api::memory_files::MemoryFileRootTable>>,
}

impl SessionScoped {
    /// 冷加载之后、启动 actor 之前：Node 群协作会话（`permission.scope = session`）的规则只在会话行里，这个会话的判决
    /// 用它代替本机项目规则集（修复线 F2，shell-permissions.md §5）；“先读后改”记录按模型侧的历史重建（基准是工作区根）。
    ///
    /// 缺陷修复（D4，tools-files.md §4）：以前冷加载不恢复“先读后改”记录（`restore_file_state` 没有调用方），关闭后再打开
    /// 或重启续写，Read 过的文件 Edit 时报 `File has not been read yet`。
    pub(crate) async fn restored(
        &self,
        session: &SessionId,
        loaded: &LoadedSession,
        rules: Option<&ProjectRules>,
        files: &dyn Files,
    ) {
        if let Some(rules) = rules {
            self.gate.scope(session, rules);
        }
        rust_cli_tools::restore_file_state(
            &self.read_files,
            session,
            &loaded.messages,
            files,
            &loaded.meta.workspace,
        )
        .await;
    }

    /// 关闭的最后一步：清掉各能力按会话保存的表。`/clear` 清 readFileState 与规则文件缓存；resume 从历史重建它们。
    fn released(&self, session: &SessionId) {
        self.context.session_closed(session);
        self.read_files.forget(session);
        self.worktrees.forget(session);
        self.gate.release(session);
        self.mcp.release(session);
        self.workspace_layer.session_closed(session);
        if let Some(acp) = &self.acp {
            acp.released(session);
        }
        self.agent_catalog.forget(session);
        self.compositions.forget(session);
        self.off_peak.forget(session);
        if let Some(modes) = &self.tool_search_modes {
            modes.forget(session);
        }
        if let Some(gates) = &self.project_memory {
            gates.forget(session);
        }
        if let Some(table) = &self.memory_files {
            table.forget(session);
        }
    }
}

/// 会话关闭的收尾（session-lifecycle.md §3.3，R1-1）：关闭开始时把条目标成 Closing；关完时释放会话之外按会话保存的
/// 状态（[`SessionScoped`]），最后移出条目（释放它的任务作用域）。执行环境与定时任务由会话自己在调用 `released` 之前
/// 释放。会话表用弱引用：表里的会话持有这个收尾者，强引用会成环。
pub(crate) struct Closer {
    pub(crate) sessions: Weak<Mutex<HashMap<SessionId, Slot>>>,
    pub(crate) scoped: SessionScoped,
    /// The process's residency ledger (W7-6, the one shared with the run service): a close retires the session there
    /// and waits for its live runs on the blocking pool.
    pub(crate) residency: Arc<SessionResidency>,
}

/// W7-6: `SessionResidency::close` on the blocking pool. Its wait is for the runs to settle, which takes their turns'
/// cleanup, so it must not hold a tokio worker. Nothing waits for its result: a stuck close is logged here, since the
/// close that started it has already returned. Without a tokio runtime (no caller in the tree) it runs on its own thread.
/// The ticket was begun on the async thread (retire and in-flight count in one step), so the job only runs it: it never
/// re-retires the session, and a reopen that came in between stays pending until the job ends.
pub(crate) fn spawn_residency_close(
    ticket: CloseTicket,
    session: &SessionId,
) -> Option<tokio::task::JoinHandle<Result<(), String>>> {
    let id = session.as_str().to_owned();
    let job = move || {
        ticket.run().map_err(|error| {
            let message = format!("{error:#}");
            tracing::error!(
                event = "session.residency_close_failed",
                session = %id,
                error = %message,
                "the session's live runs did not settle, so its close is incomplete"
            );
            message
        })
    };
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => Some(handle.spawn_blocking(job)),
        Err(_) => {
            std::thread::spawn(job);
            None
        }
    }
}

impl rust_cli_session::Released for Closer {
    /// Open → Closing（早于 SessionEnd）：从这时起打开同一个会话都等它关完，不会拿到马上要退出的 actor。
    fn closing(&self, session: &SessionId) {
        // Fork: a top-level session is closed for the agents' notice forwarders from here, before its actor exits
        // (a notice no live agent owns is no longer acknowledged into its Hub). Not under the session table lock.
        self.scoped.agents.session_closing(session);
        // W7-6: refuse new runs on the session at once, then drain its live runs off the async thread.
        let ticket = self.residency.begin_close(session.as_str());
        drop(spawn_residency_close(ticket, session));
        let Some(sessions) = self.sessions.upgrade() else {
            return;
        };
        let mut sessions = lock(&sessions);
        if let Some(Slot::Open(_)) = sessions.get(session)
            && let Some(Slot::Open(open)) = sessions.remove(session)
        {
            sessions.insert(
                session.clone(),
                Slot::Closing {
                    _open: open,
                    changing: Changing::new(),
                },
            );
        }
    }

    fn released(&self, session: &SessionId) {
        self.scoped.released(session);
        // 最后移出条目：释放作用域会中止这个会话剩下的任务（actor 已经退出，只剩标题等旁路任务）；Closing 的令牌随之
        // 丢弃，等它的打开醒来冷加载，看到的是上面已经清干净的表（先清后移，顺序不能反）。
        let slot = self.sessions.upgrade().and_then(|sessions| {
            let mut sessions = lock(&sessions);
            match sessions.get(session) {
                Some(Slot::Open(_) | Slot::Closing { .. }) => sessions.remove(session),
                Some(Slot::Loading(_)) | None => None,
            }
        });
        drop(slot);
    }
}

impl LocalKernel {
    pub(crate) fn sessions(&self) -> MutexGuard<'_, HashMap<SessionId, Slot>> {
        lock(&self.sessions)
    }

    /// 条目稳定之后的句柄：Open 给出句柄，没有条目为 None；加载中、关闭中的等它换掉再看（改名、删除、只读快照用）。
    pub(crate) async fn settled(&self, id: &SessionId) -> Option<Arc<Session>> {
        loop {
            let wait = match look(&self.sessions(), id) {
                Seen::Open(session) => return Some(session),
                Seen::Absent => return None,
                Seen::Wait(wait) => wait,
            };
            wait.cancelled().await;
        }
    }

    /// 打开的第一步：Open 给出句柄；没有条目时登记 Loading，由调用方冷加载；加载中、关闭中的等它换掉再看。
    pub(crate) async fn claim(&self, id: &SessionId) -> Claim<'_> {
        loop {
            let wait = {
                let mut sessions = self.sessions();
                match look(&sessions, id) {
                    Seen::Open(session) => return Claim::Open(session),
                    Seen::Absent => {
                        sessions.insert(id.clone(), Slot::Loading(Changing::new()));
                        return Claim::Load(Loading {
                            sessions: &self.sessions,
                            id: id.clone(),
                        });
                    }
                    Seen::Wait(wait) => wait,
                }
            };
            wait.cancelled().await;
        }
    }

    /// 启动会话 actor 并登记为 Open（`Session::spawn` 是同步调用，持锁期间不等待）。新建的会话 ID 是新的；冷加载时
    /// 这里换掉的是调用方自己登记的 Loading，它的令牌随之丢弃，等它的打开醒来拿到这个句柄。
    pub(crate) fn start(
        &self,
        state: SessionState,
        opened: Opened,
        presence: RuntimePresence,
    ) -> Arc<Session> {
        let id = state.meta.id.clone();
        // W7-6 (divergence 63): a session opened again in this process accepts runs again. While its previous close is
        // still in flight the reopen is pending, and takes effect when that close ends; it never waits here.
        let _ = self.residency.reopen(id.as_str());
        let mut sessions = self.sessions();
        if let Some(Slot::Open(open)) = sessions.get(&id) {
            return open.session.clone();
        }
        let scope = self.scope.spawner().child(format!("session/{id}"));
        let deps = SessionDeps {
            store: self.ports.store.clone(),
            ids: self.ports.ids.clone(),
            runner: self.runner.clone(),
            compositions: self.compositions.clone(),
            compactor: self.compactor.clone(),
            machines: self.ports.environments.clone(),
            max_turns: self.defaults.max_turns,
            agents: self.agents.clone(),
            cron: self.cron.clone(),
            hooks: self.hooks.clone(),
            commands: self.ext.user_commands(),
            inputs: self.inputs.clone(),
            artifacts: self.ports.artifacts.clone(),
            clock: self.ports.clock.clone(),
            operations: self.operations.clone(),
            spawner: scope.spawner(),
            closing: self.scope.spawner(),
            titles: self.titles.clone(),
            side_model: self.ports.model.clone(),
            released: self.closer.clone(),
            directory_rules: self.usage.context.clone(),
            peers: self.peers.clone(),
            detached: Some(self.detached.clone()),
            one_input_per_turn: self.one_input_per_turn,
            off_peak: self.off_peak_port.clone(),
            desktop_goals: self.desktop_goals,
            fork_while_running: self.fork_while_running,
            error_holds_queue: self.error_holds_queue,
            session_start_extras: self.session_start_extras,
            typed_compact: self.typed_compact,
            hook_rows: self.hook_rows,
            memory_agents: self.memory_agents.clone(),
        };
        let session = Arc::new(Session::spawn(deps, state, opened));
        tracing::info!(event = "session.open", session = %id, opened = ?opened, "session opened");
        sessions.insert(
            id,
            Slot::Open(Open {
                session: session.clone(),
                _scope: scope,
                _presence: presence,
            }),
        );
        session
    }
}

#[cfg(test)]
mod residency_close_tests {
    use super::*;
    use rust_cli_workflow::residency::LiveRun;
    use std::sync::mpsc::{Sender, channel};
    use std::time::Duration;

    /// A run that reports its stop and settles only when the test drops its guard.
    struct FakeRun {
        stopped: Sender<()>,
    }

    impl LiveRun for FakeRun {
        fn stop_interrupted(&self) {
            let _ = self.stopped.send(());
        }
    }

    /// W7-6: the residency close waits on the blocking pool. The runtime thread keeps running while the run settles on
    /// it, so the close's wait never holds a tokio worker.
    #[tokio::test(flavor = "current_thread")]
    async fn a_residency_close_waits_off_the_runtime_thread() {
        let residency = Arc::new(SessionResidency::with_close_wait(Duration::from_secs(5)));
        let (stopped, stops) = channel();
        let guard = residency
            .acquire("ses_close", "run_1", Arc::new(FakeRun { stopped }))
            .expect("guard");
        let session = SessionId::new("ses_close");
        let ticket = residency.begin_close("ses_close");
        let close = spawn_residency_close(ticket, &session).expect("a runtime is running");
        tokio::task::yield_now().await;
        stops
            .recv_timeout(Duration::from_secs(5))
            .expect("the close stops the live run");
        drop(guard);
        close
            .await
            .expect("the close task ends")
            .expect("the close finishes once the run settles");
    }

    /// W7-6: a close that cannot finish is reported, with the session and the run named, and nothing is retried silently.
    #[tokio::test(flavor = "current_thread")]
    async fn a_stuck_residency_close_is_reported_with_its_session() {
        let residency = Arc::new(SessionResidency::with_close_wait(Duration::from_millis(50)));
        let (stopped, _stops) = channel();
        let _held = residency
            .acquire("ses_stuck", "run_stuck", Arc::new(FakeRun { stopped }))
            .expect("guard");
        let session = SessionId::new("ses_stuck");
        let ticket = residency.begin_close("ses_stuck");
        let close = spawn_residency_close(ticket, &session).expect("a runtime is running");
        let error = close
            .await
            .expect("the close task ends")
            .expect_err("the run never settles");
        let text = format!("{error:#}");
        assert!(text.contains("ses_stuck"), "{text}");
        assert!(text.contains("run_stuck"), "{text}");
    }
}
