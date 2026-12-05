//! 子代理与任务清单（docs/specs/rust-cli/agents.md）。
//!
//! 内容：Agent 工具、内置与自定义 agent、子循环（子会话
//! `sess_subagent_agent_*` 加 `parent_id`，经 [`SubagentQueries`] 跑）、前台与后台、
//! `<task-notification>`、ListAgents、SendMessage、TaskStop；Task v2 四个工具（库外文件，变化后
//! 投影到 Node 的 `todo` 表）。
//!
//! 不做 IO：会话经 [`SessionStore`]，工作区文件经执行端口（kernel-api `machine`），任务清单经 [`TaskListStore`]。
//! runtime 组装：[`Agents::registry`] 是主线程的工具注册表，[`Agents::track`] 包住主循环，
//! [`Agents::signals`] 交给会话 actor，[`AgentCatalog`] 交给 context 作 agent 清单。

mod agent_tool;
mod child;
mod context;
mod custom;
mod default_model;
mod definitions;
mod desktop_prompt;
mod doing;
mod enqueue_log;
mod fork;
mod frontmatter;
mod live;
mod messaging;
mod mirror;
mod monitors;
mod peer_send;
mod persistent_memory;
pub use persistent_memory::configured_root;
pub mod actor_turn;
#[cfg(test)]
#[path = "actor_turn_entry_tests.rs"]
mod actor_turn_entry_tests;
mod escalate;
#[cfg(test)]
#[path = "escalate_tests.rs"]
mod escalate_tests;
#[cfg(test)]
#[path = "live_actor_tests.rs"]
mod live_actor_tests;
#[cfg(test)]
#[path = "mutating_tests.rs"]
mod mutating_tests;
mod plugin;
mod report;
mod respond;
mod routes;
mod routing;
mod runs;
mod selection_check;
mod shell_notices;
mod signals;
mod spawn;
mod stall;
#[cfg(test)]
#[path = "stop_subagent_tests.rs"]
mod stop_subagent_tests;
mod submit;
#[cfg(test)]
#[path = "submit_tests.rs"]
mod submit_tests;
mod task_output;
mod task_stop;
mod tasks;
mod toolset;
mod views;
#[cfg(test)]
#[path = "workflow_tasks_tests.rs"]
mod workflow_tasks_tests;

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use rust_cli_base::Spawner;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::agents::{AgentSignal, AgentSignals, SubagentQueries, TaskListStore};
use rust_cli_kernel_api::clock::{Clock, Ids};
use rust_cli_kernel_api::ids::{AgentId, MachineName, SessionId};
use rust_cli_kernel_api::machine::MachineEnv;
use rust_cli_kernel_api::mcp_state::McpConnections;
use rust_cli_kernel_api::orchestration::{ContextBuilder, QueryRunner, ToolRegistry, ToolSnapshot};
use rust_cli_kernel_api::store::SessionStore;
use rust_cli_kernel_api::tool::Tool;

pub use agent_tool::AgentTool;
pub use context::AgentCatalog;
pub use definitions::{AgentDefinition, AgentSource, builtins};
pub use plugin::PluginAgentFile;
pub use stall::StallConfig;
pub use tasks::{MemoryTaskLists, task_tools_enabled};

use crate::live::Live;
use crate::runs::{RunBook, Tracked};
use crate::signals::Hub;
use crate::tasks::TaskBoard;

/// agents 用到的端口，由 runtime 注入。
#[derive(Clone)]
pub struct AgentsPorts {
    pub store: Arc<dyn SessionStore>,
    pub ids: Arc<dyn Ids>,
    pub clock: Arc<dyn Clock>,
    /// 执行环境的注册表（R3，remote-exec.md §20.6、§20.7.2）：子会话缺省在它的主 env 上（后台命令的通知、monitor、
    /// shell 当前目录、TaskStop，§15.8.1），远端机器上的后台通知、monitor 与 TaskStop 经它找到那台机器。工作线 F131：
    /// 以前另存一份主 env，与注册表给的是同一份。
    pub machines: Arc<dyn rust_cli_kernel_api::env_registry::EnvironmentRegistry>,
    pub tasks: Arc<dyn TaskListStore>,
    /// Fork: the store's read queries; a reopened top-level session's persisted subagent children come from it
    /// (`StoreQueries::subagent_child_ids`, shell_notices.rs).
    pub store_queries: Arc<dyn rust_cli_kernel_api::store::StoreQueries>,
    pub queries: Arc<dyn SubagentQueries>,
    /// 主线程的上下文组装；子代理的 attachment 也由它按 `QuerySource::Subagent` 产生。
    pub context: Arc<dyn ContextBuilder>,
    /// 主循环与子循环共用的压缩器（修复线 F112）：只读查看的快照用它算子代理的 ctx 与上下文提示（tui-panels.md §1.7）。
    pub compactor: Arc<dyn rust_cli_kernel_api::compaction::Compactor>,
    /// agent 类型的来源；与 context 的 agent 清单是同一个实例（插件 agent 由 runtime 设置）。
    pub catalog: Arc<AgentCatalog>,
    /// 后台子代理在这里启动。
    pub spawner: Spawner,
    /// 本机的同伴会话（ListAgents 的同伴段、SendMessage 发给同伴；docs/specs/rust-cli/cross-session.md）。
    pub peers: Arc<dyn rust_cli_kernel_api::peers::PeerMessaging>,
    /// 操作上下文的工厂（同会话 actor 的 `SessionDeps::operations`）：子代理里停掉 monitor 的操作上下文。
    pub operations: rust_cli_kernel_api::env::Operations,
    /// Fork: incognito profiles by session; a child session inherits its parent's.
    pub incognito: rust_cli_kernel_api::incognito::IncognitoProfiles,
    /// Fork: each session's workspace; a spawned child records its own (its parent's workspace),
    /// so it reads the same per-workspace MCP group.
    pub sessions: rust_cli_kernel_api::workspace_key::SessionWorkspaces,
    /// Fork (rule 17): the skill catalog's grants for the subagent runs (`skills` in a profile).
    pub skill_grants: Arc<dyn rust_cli_kernel_api::subagent_config::SubagentSkillGrants>,
    /// Fork (slice 3 layer B): the Host's off-peak port. Every start of a subagent, a resume included, binds it to the
    /// session's current open run through it (`OffPeakPort::child_binding`). None outside the desktop Host.
    pub off_peak: Option<Arc<dyn rust_cli_kernel_api::off_peak::OffPeakPort>>,
    /// Fork (specs/fork-rust-project-memory.md, slice 1): the Host's per-session memory switch. With it, a child's
    /// persistent memory root is offered only while its root session's switch is on (Node `memory.enabled`). None
    /// (the TUI and `-p`): no Host switch.
    pub project_memory: Option<Arc<rust_cli_kernel_api::project_memory::ProjectMemoryGates>>,
    /// Fork (specs/fork-rust-project-memory.md, slice 3): the memory directory each session's Write and Edit may use. A
    /// child with a persistent memory root registers it here for the length of its run, so the memory permission rule and
    /// the `originSessionId` stamp apply to it. None: no such rule (the TUI and `-p`).
    pub memory_files: Option<Arc<rust_cli_kernel_api::memory_files::MemoryFileRootTable>>,
}

/// Task v2 四个工具开不开（[`task_tools_enabled`]）。
#[derive(Debug, Clone, Default)]
pub enum TaskTools {
    #[default]
    Off,
    On,
    /// 按新会话的缺省模型算（工作线 F140，performance.md §12.3）：缺省模型可能在内核建好之后才定下，所以工具一直在
    /// 注册表里、按它启用或藏起。内核在缺省模型定下之后才建会话，回合里读到的总是定下的值。
    ByDefaultModel(rust_cli_kernel_api::default_model::DefaultModel),
}

impl TaskTools {
    pub(crate) fn enabled(&self) -> bool {
        match self {
            Self::Off => false,
            Self::On => true,
            Self::ByDefaultModel(default) => task_tools_enabled(&default.current().model, false),
        }
    }
}

/// 开关。
#[derive(Debug, Clone, Default)]
pub struct AgentsConfig {
    /// Task v2 四个工具。
    pub task_tools: TaskTools,
    /// 子代理跑完时若还有在跑的后台子代理就停放、等它们的通知后续跑（只在交互模式这样做；
    /// `-p` 不停放，agents.md §5.1）。
    pub keep_alive: bool,
    /// 后台子代理能询问用户（交互界面；`-p` 与 stream-json 不询问，agents.md §4.1.1）。
    pub background_prompts: bool,
    /// fork 子代理（修复线 L-A，agents.md §8.1）：交互会话打开，`-p` 关。打开时 Agent 用 fork 写法、全部在后台。
    pub fork: bool,
    /// Fork (rule 18): the storage root of subagent persistent memory (Node `memory.storageRoot`); None disables it.
    pub agent_memory_root: Option<std::path::PathBuf>,
    /// Fork (node_desktop): register Node's TaskOutput tool (the desktop agent's regression
    /// drives background Bash through it). Off keeps the CLI's tool list unchanged.
    pub node_desktop: bool,
    /// 后台子代理的无进展提醒（Node `subagents.backgroundStallNotifyMs` 与 `backgroundStallMaxIntervalMs`）。
    pub stall: StallConfig,
}

impl AgentsPorts {
    /// 一台机器：主 env，或注册表里那台额外机器；没连上时是“没连上”的机器（调用报错）。
    pub(crate) fn machine_named(&self, name: &MachineName) -> MachineEnv {
        self.machines
            .machine(name)
            .unwrap_or_else(|| MachineEnv::unavailable(name.as_str()))
    }
}

pub(crate) struct Core {
    pub(crate) ports: AgentsPorts,
    pub(crate) catalog: Arc<AgentCatalog>,
    pub(crate) runs: Arc<RunBook>,
    pub(crate) live: Arc<Live>,
    pub(crate) hub: Hub,
    pub(crate) board: TaskBoard,
    /// 子代理里的 Monitor（agents.md §5.3，工作线 F83）。
    pub(crate) monitors: monitors::MonitorBoard,
    /// Fork (node_desktop): the live child runs for the child sessions' actors (side tabs).
    pub(crate) mirrors: mirror::Mirrors,
    pub(crate) keep_alive: bool,
    pub(crate) background_prompts: bool,
    pub(crate) fork: bool,
    /// Fork (node_desktop): an Agent call runs in the foreground unless it asks for the background
    /// (Node `agent.ts`: `runInBackground: run_in_background === true`).
    pub(crate) node_desktop: bool,
    /// Fork (rule 18): see [`AgentsConfig::agent_memory_root`].
    pub(crate) agent_memory_root: Option<std::path::PathBuf>,
    /// Fork (W8a, 9.48): the workflow runs of the sessions. A TaskStop or the user's stop of a run reaches its port; the
    /// composition sets it once the run service exists, so until then no id is a run.
    pub(crate) run_sessions:
        std::sync::OnceLock<Arc<dyn rust_cli_kernel_api::workflow_run::DynamicWorkflowRunSessions>>,
    /// 主线程的完整注册表（基础工具 + 本 crate 的工具）；子代理从它过滤。弱引用：注册表里的工具持有 Core，
    /// 两者在 [`Agents::new`] 里用 `Arc::new_cyclic` 一次建好，没有“先建后接”的空档。
    registry: Weak<AgentRegistry>,
}

impl Core {
    /// 主线程的注册表；内核已经释放它时（关闭中还在跑的后台子代理）为 None。
    ///
    /// 缺陷修复（审查 R1-13）：原来注册表先建后接（`OnceLock`），取不到时给一个空注册表，子代理会静默地不带任何
    /// 工具运行。现在构造时就接好，取不到只可能是内核已释放，调用方按失败结束子代理。
    pub(crate) fn registry(&self) -> Option<Arc<dyn ToolRegistry>> {
        self.registry
            .upgrade()
            .map(|registry| registry as Arc<dyn ToolRegistry>)
    }

    /// Fork (specs/fork-rust-automations.md, "Who decides before the binding"): Node's `Cannot start subagent: ...` for
    /// a definition's own selection, except inside an open off-peak run whose selection overrides the child's (the
    /// child is then started on the run's model, and its own is never validated). `session` is the one that starts
    /// or resumes the child; its root session owns the run.
    pub(crate) async fn selection_refusal(
        &self,
        definition: &AgentDefinition,
        session: &SessionId,
    ) -> Option<String> {
        if let Some(port) = &self.ports.off_peak
            && port.overrides_child_selection(&self.live.root_of(session))
        {
            return None;
        }
        self.catalog.selection_refusal(definition).await
    }
}

/// 主线程的工具：基础工具在前，本 crate 的工具在后。
struct AgentRegistry {
    base: Arc<dyn ToolRegistry>,
    own: Vec<Arc<dyn Tool>>,
    core: Arc<Core>,
}

impl AgentRegistry {
    /// 本 crate 的工具里启用、没被基础注册表藏起来的（整个工具的 deny 规则，tools-files.md §1.1.1）。
    ///
    /// 修 bug（工作线 F69）：以前 Agent、TaskStop 等被 deny 时仍在清单里，调用后才被拒。
    fn own_visible(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.own
            .iter()
            .filter(|tool| tool.is_enabled() && !self.base.hides(tool.name()))
    }
}

impl ToolRegistry for AgentRegistry {
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools = self.base.tools();
        tools.extend(self.own_visible().cloned());
        tools
    }

    /// 基础注册表的快照（同一时点的 MCP 状态，query.md §1.3）加上本 crate 的工具。
    fn snapshot(&self, session: &SessionId) -> ToolSnapshot {
        let mut snapshot = self.base.snapshot(session);
        snapshot.tools.extend(self.own_visible().cloned());
        snapshot
    }

    fn mcp(&self) -> Option<Arc<dyn McpConnections>> {
        self.base.mcp()
    }

    fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        match self
            .own
            .iter()
            .find(|tool| rust_cli_kernel_api::tool::answers_to(tool.as_ref(), name))
        {
            // 任务工具按缺省模型启用（[`TaskTools::ByDefaultModel`]）：没启用的同没注册一样找不到。本 crate 别的工具都启用。
            Some(tool) if self.base.hides(tool.name()) || !tool.is_enabled() => None,
            Some(tool) => Some(tool.clone()),
            None => self.base.find(name),
        }
    }

    fn find_for(&self, session: &SessionId, name: &str) -> Option<Arc<dyn Tool>> {
        match self
            .own
            .iter()
            .find(|tool| rust_cli_kernel_api::tool::answers_to(tool.as_ref(), name))
        {
            Some(tool) if self.base.hides(tool.name()) || !tool.is_enabled() => None,
            Some(tool) => Some(tool.clone()),
            None => self.base.find_for(session, name),
        }
    }

    fn hides(&self, name: &str) -> bool {
        self.base.hides(name)
    }

    fn withheld(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.base.withheld(name)
    }

    /// 本 crate 的工具接在基础注册表的后面，顺序同基础注册表（工作线 F134：以前是缺省的 false，基础注册表也是 false）。
    fn keeps_order(&self) -> bool {
        self.base.keeps_order()
    }
}

pub struct Agents {
    core: Arc<Core>,
    registry: Arc<AgentRegistry>,
}

impl Agents {
    pub fn new(ports: AgentsPorts, base: Arc<dyn ToolRegistry>, config: AgentsConfig) -> Self {
        let live = Arc::new(Live::new(ports.clock.clone()));
        // Fork: a subagent's catalog lookups use its root session's Host snapshot.
        let tree = Arc::downgrade(&live);
        ports
            .catalog
            .set_roots(Arc::new(move |session: &SessionId| {
                tree.upgrade()
                    .map_or_else(|| session.clone(), |live| live.root_of(session))
            }));
        if config.node_desktop {
            ports.catalog.set_node_desktop();
        }
        let registry = Arc::new_cyclic(|registry: &Weak<AgentRegistry>| {
            let core = Arc::new(Core {
                catalog: ports.catalog.clone(),
                board: TaskBoard::new(ports.tasks.clone(), &ports.spawner),
                ports,
                runs: Arc::default(),
                live,
                hub: Hub::default(),
                monitors: monitors::MonitorBoard::default(),
                mirrors: mirror::Mirrors::default(),
                keep_alive: config.keep_alive,
                background_prompts: config.background_prompts,
                fork: config.fork,
                node_desktop: config.node_desktop,
                agent_memory_root: config.agent_memory_root.clone(),
                run_sessions: std::sync::OnceLock::new(),
                registry: registry.clone(),
            });
            let mut own: Vec<Arc<dyn Tool>> = vec![Arc::new(AgentTool { core: core.clone() })];
            own.extend(messaging::tools(&core));
            if !matches!(config.task_tools, TaskTools::Off) {
                own.extend(tasks::tools(&core, &config.task_tools));
            }
            // Fork (node_desktop): only the app-server's agent exposes Node's TaskOutput.
            if config.node_desktop {
                own.push(Arc::new(task_output::TaskOutputTool { core: core.clone() }));
            }
            AgentRegistry { base, own, core }
        });
        // 无进展提醒的钟：弱引用，注册表释放后驱动结束（stall.rs）。
        stall::spawn(
            Arc::downgrade(&registry.core),
            config.stall,
            &registry.core.ports.spawner,
        );
        Self {
            core: registry.core.clone(),
            registry,
        }
    }

    /// 主线程的工具注册表。
    pub fn registry(&self) -> Arc<dyn ToolRegistry> {
        self.registry.clone()
    }

    /// 包住主循环：登记每次运行的模型与模式，Agent 工具按 `RunId` 取父运行的值。
    pub fn track(&self, runner: Arc<dyn QueryRunner>) -> Arc<dyn QueryRunner> {
        Arc::new(Tracked {
            inner: runner,
            book: self.core.runs.clone(),
        })
    }

    /// 交给会话 actor 的信号来源。
    pub fn signals(&self) -> Arc<dyn AgentSignals> {
        Arc::new(Signals(self.core.clone()))
    }

    /// Fork (W8a, 9.48): the composition sets the workflow runs' sessions once, so a TaskStop or a user's stop of a run
    /// reaches the run port. A second set is refused and keeps the first.
    pub fn set_run_sessions(
        &self,
        sessions: Arc<dyn rust_cli_kernel_api::workflow_run::DynamicWorkflowRunSessions>,
    ) -> bool {
        self.core.run_sessions.set(sessions).is_ok()
    }

    /// 任务提醒读的任务清单（agents.md §7.4）：子会话读顶层会话的清单。
    pub fn task_reader(&self) -> Arc<dyn rust_cli_kernel_api::agents::TaskReader> {
        Arc::new(TaskLists(self.core.clone()))
    }

    /// Fork: the ACP plan writer (kernel-api `TaskPlanWriter`), through the same task board as the task tools.
    pub fn task_plan_writer(&self) -> Arc<dyn rust_cli_kernel_api::agents::TaskPlanWriter> {
        Arc::new(TaskLists(self.core.clone()))
    }
}

#[async_trait]
impl rust_cli_kernel_api::agents::TaskPlanWriter for TaskLists {
    async fn replace(
        &self,
        session: &SessionId,
        tasks: Vec<rust_cli_kernel_api::agents::TaskRecord>,
    ) -> Result<Vec<rust_cli_kernel_api::agents::TaskRecord>, rust_cli_kernel_api::store::StoreError>
    {
        let list = self.0.live.root_of(session);
        let replaced = Arc::new(std::sync::Mutex::new(Vec::new()));
        let slot = replaced.clone();
        let change: tasks::Change = Box::new(move |current| {
            // A plan sent again unchanged keeps the list and its IDs, so an agent repeating its plan writes nothing.
            if same_steps(&current.tasks, &tasks) {
                *slot.lock_unpoisoned() = current.tasks.clone();
                return (String::new(), false);
            }
            // IDs are never reused (`TaskList::high_water_mark`): the plan is numbered after the highest ID ever
            // issued, so a model's `TaskUpdate` of an older ID cannot reach a plan step.
            let mut tasks = tasks;
            for task in &mut tasks {
                current.high_water_mark += 1;
                task.id = current.high_water_mark.to_string();
            }
            *slot.lock_unpoisoned() = std::mem::replace(&mut current.tasks, tasks);
            (String::new(), true)
        });
        let (_, written) = self.0.board.update(&list, change).await?;
        if let Some(written) = written {
            let value = serde_json::to_value(&written.tasks).unwrap_or(serde_json::Value::Null);
            self.0.hub.tasks_changed(&list, value);
        }
        let mut old = std::mem::take(&mut *replaced.lock_unpoisoned());
        old.sort_by_key(|task| task.id.parse::<u64>().unwrap_or(u64::MAX));
        Ok(old)
    }
}

/// Whether `plan` lists the same steps as `tasks` in ID order: subject, status and priority, the fields a plan
/// carries (Node's todo). Other Task v2 fields do not count.
fn same_steps(
    tasks: &[rust_cli_kernel_api::agents::TaskRecord],
    plan: &[rust_cli_kernel_api::agents::TaskRecord],
) -> bool {
    use rust_cli_kernel_api::agents::TaskRecord;
    // node-store `task_lists`: a missing or unknown priority is the `medium` placeholder.
    fn priority(task: &TaskRecord) -> &str {
        task.metadata
            .as_ref()
            .and_then(|metadata| metadata.get("priority"))
            .and_then(serde_json::Value::as_str)
            .filter(|priority| ["high", "medium", "low"].contains(priority))
            .unwrap_or("medium")
    }
    fn step(task: &TaskRecord) -> (&str, rust_cli_kernel_api::agents::TaskStatus, &str) {
        (task.subject.as_str(), task.status, priority(task))
    }
    let mut ordered: Vec<_> = tasks.iter().collect();
    ordered.sort_by_key(|task| task.id.parse::<u64>().unwrap_or(u64::MAX));
    ordered.len() == plan.len() && ordered.into_iter().map(step).eq(plan.iter().map(step))
}

struct TaskLists(Arc<Core>);

#[async_trait]
impl rust_cli_kernel_api::agents::TaskReader for TaskLists {
    async fn tasks(&self, session: &SessionId) -> Vec<rust_cli_kernel_api::agents::TaskRecord> {
        let list = self.0.live.root_of(session);
        let mut tasks = match self.0.board.read(&list).await {
            Ok(list) => list.tasks,
            Err(error) => {
                tracing::warn!(%error, "the task list could not be read for the reminder");
                Vec::new()
            }
        };
        // 按数字 ID 升序（ID 是递增的十进制数）。
        tasks.sort_by_key(|task| task.id.parse::<u64>().unwrap_or(u64::MAX));
        tasks
    }
}

struct Signals(Arc<Core>);

#[async_trait]
impl AgentSignals for Signals {
    fn signals(&self, session: &SessionId) -> BoxStream<'static, AgentSignal> {
        self.0.hub.subscribe(session)
    }

    fn workflow_notice(
        &self,
        session: &SessionId,
        text: String,
        workflow: Option<serde_json::Value>,
    ) {
        self.0.hub.workflow_notice(session, text, workflow);
    }

    fn session_opened(&self, meta: &rust_cli_kernel_api::store::SessionMeta) {
        shell_notices::adopt(&self.0, meta);
    }

    async fn stall_current(
        &self,
        _session: &SessionId,
        stall: &rust_cli_kernel_api::agents::AgentStall,
    ) -> bool {
        self.0.live.stall_current(stall)
    }

    fn session_closing(&self, session: &SessionId) {
        shell_notices::closing(&self.0, session);
    }

    fn sessions_erased(&self, sessions: &[SessionId]) {
        shell_notices::erased(&self.0, sessions);
    }

    fn running_agent_sessions(&self, sessions: &[SessionId]) -> Vec<SessionId> {
        self.0.live.running_in(sessions)
    }

    fn child_live(
        &self,
        session: &SessionId,
    ) -> Option<rust_cli_kernel_api::agents::ChildLiveFeed> {
        self.0.node_desktop.then(|| self.0.mirrors.feed(session))
    }

    fn child_run(&self, session: &SessionId) -> Option<rust_cli_kernel_api::agents::ChildLiveFeed> {
        self.0
            .node_desktop
            .then(|| self.0.mirrors.run_feed(session))
    }

    async fn ack(&self, session: &SessionId, seq: u64) {
        self.0.hub.ack(session, seq);
    }

    async fn background(&self, session: &SessionId) -> Vec<AgentId> {
        let mut agents = self.background_agents(session).await;
        // 子代理子会话里还在跑或通知未 ack 的后台命令（agents.md §5.2 第 4 条，L18）。转发任务先交出通知
        // 再 ack，所以一条通知要么还在执行环境里、要么已在子代理的邮箱或 `signals::Hub` 里，没有两头都看不到的空档。
        for command in shell_notices::background_commands(&self.0, session).await {
            if !agents.contains(&command) {
                agents.push(command);
            }
        }
        agents
    }

    /// 还在跑的后台子代理（含停放的；与 TaskStop 的“能停”同一个判断，tui-display.md §3.1）。
    /// 回合结束那一行要等的后台子代理（tui-display.md §2.7，修复线 F118）；`background` 也从它开始。
    async fn background_agents(&self, session: &SessionId) -> Vec<AgentId> {
        // 先看运行状态、再看通知：子代理结束时在同一把锁里送出通知再标记结束（`routing`），所以读到
        // “已结束”时通知一定已在等候（或已 ack），两次读之间不会两头都落空。嵌套的后台子代理也算：
        // 它的通知可能送到这个顶层会话（agents.md §5.1）。
        let mut agents: Vec<AgentId> = self
            .0
            .live
            .background_in(session)
            .into_iter()
            .map(|agent| agent.agent)
            .collect();
        for pending in self.0.hub.pending(session) {
            if !agents.contains(&pending) {
                agents.push(pending);
            }
        }
        agents
    }

    /// Fork (slice 3 layer B): same sources as `background_agents` (live background agents, notices not acked), kept to
    /// the agents that inherited `execution`. The state is read before the notices, as there.
    async fn off_peak_work(
        &self,
        session: &SessionId,
        execution: &str,
    ) -> rust_cli_kernel_api::agents::OffPeakAgentWork {
        let ours = |agent: &live::LiveAgent| agent.off_peak_execution.as_deref() == Some(execution);
        let running = self.0.live.background_in(session).iter().any(ours);
        let notifying = self
            .0
            .hub
            .pending(session)
            .iter()
            .any(|agent| self.0.live.get(agent).is_some_and(|agent| ours(&agent)));
        rust_cli_kernel_api::agents::OffPeakAgentWork { running, notifying }
    }

    /// Fork (slice 3 layer B, Node `OffPeakRuntimeExecution.cancel`): each background subagent that inherited `execution` is
    /// stopped as a user stop does (`/tasks`); its terminal notice is stamped with the run and dropped by the session.
    async fn off_peak_stop(
        &self,
        session: &SessionId,
        execution: &str,
        operation: rust_cli_kernel_api::env::OperationContext,
    ) {
        let ours: Vec<AgentId> = self
            .0
            .live
            .background_in(session)
            .iter()
            .filter(|agent| agent.off_peak_execution.as_deref() == Some(execution))
            .map(|agent| agent.agent.clone())
            .collect();
        for agent in ours {
            if let Err(error) = self
                .stop_task(session, agent.as_str(), operation.clone())
                .await
            {
                tracing::warn!(%error, agent = %agent, "an off-peak subagent was not stopped");
            }
        }
    }

    async fn background_entries(
        &self,
        session: &SessionId,
    ) -> Vec<rust_cli_kernel_api::manage::BackgroundEntry> {
        self.0
            .live
            .background_in(session)
            .iter()
            .map(views::background_entry)
            .collect()
    }

    /// 用户停止（`/tasks`）：主线程的可见范围，与 TaskStop 工具同一个函数。
    async fn stop_task(
        &self,
        session: &SessionId,
        task: &str,
        operation: rust_cli_kernel_api::env::OperationContext,
    ) -> Result<String, String> {
        let tool = task_stop::TaskStopTool {
            core: self.0.clone(),
        };
        let machine = self.0.ports.machines.primary_machine();
        let caller = task_stop::Caller {
            session,
            agent: None,
            machine: &machine,
            operation: &operation,
            by_user: self.0.node_desktop,
            user: true,
        };
        tool.stop(task, &caller)
            .await
            .map(|stopped| stopped.message())
            .map_err(|error| error.to_string())
    }

    /// Fork (desktop `stopSubagent`, specs/fork-rust-agent-parity.md B2): the guarded user stop of one run. A parked
    /// agent ends as a `/tasks` stop of it does (`KilledByUser` on the desktop, its child's background commands stopped).
    async fn stop_subagent(
        &self,
        session: &SessionId,
        agent: &AgentId,
        execution: &str,
        operation: rust_cli_kernel_api::env::OperationContext,
    ) -> Result<(), rust_cli_kernel_api::agents::SubagentStopRefusal> {
        use rust_cli_kernel_api::agents::SubagentStopRefusal;
        match self.0.live.stop_execution(session, agent, execution) {
            live::GuardedStop::Aborted => Ok(()),
            live::GuardedStop::NotFound => Err(SubagentStopRefusal::NotFound),
            live::GuardedStop::NotRunning => Err(SubagentStopRefusal::NotRunning),
            live::GuardedStop::Parked(execution) => {
                let tool = task_stop::TaskStopTool {
                    core: self.0.clone(),
                };
                let machine = self.0.ports.machines.primary_machine();
                let caller = task_stop::Caller {
                    session,
                    agent: None,
                    machine: &machine,
                    operation: &operation,
                    by_user: true,
                    user: true,
                };
                tool.stop_parked(agent, execution, &caller)
                    .await
                    .then_some(())
                    .ok_or(SubagentStopRefusal::NotRunning)
            }
        }
    }

    /// 输入框下面的子代理列表（tui-panels.md §1.1）。
    async fn subagents(
        &self,
        session: &SessionId,
    ) -> Vec<rust_cli_kernel_api::panels::SubagentEntry> {
        views::entries(&self.0.live, session)
    }

    fn subagent_changes(&self) -> BoxStream<'static, ()> {
        views::changes(&self.0.live)
    }

    /// 列表的行与 pill 里的子代理：`live::Live` 的同一次读取（修复线 F34）。
    async fn tasks_snapshot(
        &self,
        session: &SessionId,
    ) -> rust_cli_kernel_api::panels::TasksSnapshot {
        let mut snapshot = views::tasks(&self.0.live, session);
        snapshot.workflows = self.workflow_runs(session).await;
        snapshot
    }

    /// Fork (9.55): the session's live workflow runs in launch order, read from the run port (9.52). No port wired answers
    /// none. A failed read answers none for this refresh (logged), so the list is empty until the next good read; 9.52's
    /// keep-the-last-list is not carried over to the TUI's snapshot.
    async fn workflow_runs(
        &self,
        session: &SessionId,
    ) -> Vec<rust_cli_kernel_api::panels::WorkflowRunTask> {
        let Some(sessions) = self.0.run_sessions.get() else {
            return Vec::new();
        };
        match sessions.for_session(session).background_runs().await {
            // `/tasks` lists the runs in flight; the ended works the background list keeps (9.65, 911) are not tasks.
            Ok(runs) => runs
                .into_iter()
                .filter(|run| {
                    run.status == rust_cli_kernel_api::workflow_run::BackgroundRunStatus::Running
                })
                .map(|run| rust_cli_kernel_api::panels::WorkflowRunTask {
                    id: run.run_id.as_str().to_owned(),
                    title: run.title,
                    started_at_ms: run.started_at_ms,
                })
                .collect(),
            Err(error) => {
                tracing::warn!(event = "agents.workflow_runs.read_failed", error = %error, "reading the workflow runs for /tasks failed");
                Vec::new()
            }
        }
    }

    /// Fork (9.55): ticks when the session's live runs change, so `/tasks` re-reads them when a run settles on its own (749).
    fn workflow_changes(&self, session: &SessionId) -> Option<BoxStream<'static, ()>> {
        let changes = self
            .0
            .run_sessions
            .get()?
            .for_session(session)
            .background_changes()?;
        Some(
            futures_util::stream::unfold(changes, |mut changes| async move {
                changes.changed().await.ok().map(|()| ((), changes))
            })
            .boxed(),
        )
    }

    /// 只读查看（tui-panels.md §1.4）：子会话的存储是唯一事实源。
    async fn subagent_view(
        &self,
        session: &SessionId,
        agent: &AgentId,
    ) -> Result<
        rust_cli_kernel_api::session_api::SessionView,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        views::view(&self.0, session, agent).await
    }
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "machines_tests.rs"]
mod machines_tests;

#[cfg(test)]
#[path = "default_model_start_tests.rs"]
mod default_model_start_tests;
