//! 内核组装（docs/specs/rust-cli/README.md §3）。
//!
//! 把各能力 crate 的实现接到端口上，得到实现 [`Kernel`] 的 [`LocalKernel`]；不含任何适配器，
//! 适配器（模型、执行环境、存储）由入口 crate 构造后经 [`Ports`] 传入。时间与 ID 也经 [`Ports`] 注入：本机实现是
//! node-store 的 `SystemClock` / `NodeIds`（F7 从这里移走，内核 crate 不碰系统时钟与随机源，README §4）。
//!
//! 每个会话一个 actor，运行在自己的子任务作用域里；内核释放时根作用域中止全部会话任务。

mod acp;
pub mod actor_turns;
#[cfg(test)]
mod actor_turns_tests;
mod agents;
// Fork: specs/fork-rust-node-helper.md F3.
mod app_tool;
mod assemble;
mod catalog;
mod config;
mod directory;
mod export;
mod ext;
mod hook_transcripts;
mod kernel;
mod late;
mod listings;
mod memory_agent;
mod memory_dream;
mod memory_seed;
// Fork: the `LSP` tool's availability before a main-thread run (specs/fork-rust-lsp.md "Tool (D2)").
mod lsp_tool;
mod permissions;
mod projects;
mod sampling;
mod search_gate;
mod table;
mod usage;
pub mod workflow_assembly;
mod workflow_gate;
// Fork: EvalWorkflowSnippet's service on the Rust engine (W7-8c, specs/fork-rust-workflow-engine.md, 9.28).
pub mod workflow_bindings;
pub mod workflow_owner;
pub mod workflow_quota;
pub mod workflow_run;
mod workflow_run_terminal;
pub mod workflow_snippet;
mod workspace_sessions;

use std::sync::Arc;

/// Fork (rule 18): the agent-memory storage root when `features.memory` and `memory.use` allow it (see
/// `rust_cli_agents::configured_root`).
pub use rust_cli_agents::configured_root as configured_agent_memory_root;

use async_trait::async_trait;
use rust_cli_agents::{AgentCatalog, MemoryTaskLists};
use rust_cli_base::TaskScope;
use rust_cli_ext::Ext;
use rust_cli_hooks::HookEngine;
use rust_cli_kernel_api::agents::{AgentSignals, TaskListStore};
use rust_cli_kernel_api::clock::{Clock, Ids};
use rust_cli_kernel_api::default_model::DefaultModel;
use rust_cli_kernel_api::env::Operations;
use rust_cli_kernel_api::env_registry::EnvironmentRegistry;
use rust_cli_kernel_api::ids::{OwnerEpoch, SessionId, TraceId};
use rust_cli_kernel_api::machine::MachineEnv;
use rust_cli_kernel_api::model::ModelPort;
use rust_cli_kernel_api::orchestration::{Compactor, QueryRunner};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::session_api::{
    CreateSession, Kernel, KernelError, SessionHandle, StartSource,
};
use rust_cli_kernel_api::store::{
    ArtifactStore, Fact, FactBatch, SessionFilter, SessionKind, SessionMeta, SessionSummary, Store,
};
use rust_cli_kernel_api::tool::ReadFileStates;
use rust_cli_policy::PolicyGate;
use rust_cli_query::{QueryLoop, QueryParts};
use rust_cli_session::{Opened, Session, SessionState};
use table::{Closer, OpenSessions};

use crate::assemble::SurfaceTraits;

pub use acp::{AcpSetup, external_agent};
pub use ext::{DreamExtension, DynamicWorkflowGating, ExtConfig, Extensions};
pub use hook_transcripts::LocalHookTranscripts;
pub use rust_cli_compact::{AutoCompactAt, CompactConfig, Thresholds as CompactThresholds};
pub use rust_cli_context::{
    Attribution, CommunicationPrompt, ContextConfig, DesktopContext, InstructionLookup,
    OutputStyle, Surface,
};
pub use workflow_gate::wired_workflow_tools;
// hooks 快照（`LocalKernel::replace_hooks` 的参数）：前端的测试组装它不必依赖 hooks crate（修复线 F37 的 TUI 测试）。
pub use rust_cli_hooks::{HookSource, HooksConfig, HooksSettings};
pub use rust_cli_query::{RequestLimits, ThinkingTokens};
pub use rust_cli_session::{PeerDeps, TitleModel};
pub use rust_cli_tools::BashTimeouts;

/// 内核需要的全部端口。
#[derive(Clone)]
pub struct Ports {
    pub model: Arc<dyn ModelPort>,
    /// 执行环境的注册表（R0 只有本机，remote-exec.md §15.8.1）：内核建好时取本机的机器与本机服务分给各能力。
    pub environments: Arc<dyn EnvironmentRegistry>,
    /// 会话存储的三个端口（生命周期、本机设置、只读查询，审查 K7）：一个适配器实现全部；runtime 按能力分给会话、子代理、
    /// 判决链的读回与前端的查询。
    pub store: Arc<dyn Store>,
    pub artifacts: Arc<dyn ArtifactStore>,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn Ids>,
}

/// 冷加载的会话没有记录模型或模式时使用的默认值。
#[derive(Debug, Clone)]
pub struct Defaults {
    /// 新会话的缺省模型。TUI 里它可能在内核建好之后才定下（工作线 F140，performance.md §12.3）：建会话与开会话先等它。
    pub selection: DefaultModel,
    pub mode: PermissionMode,
    /// 每次提问最多几轮（`--max-turns`）；None 不限制。
    pub max_turns: Option<u32>,
    /// 启动参数点名了 Glob 或 Grep：有 Bash 时也暴露这两个工具
    /// （tools-files.md §1.1）。
    pub search_tools: bool,
    /// 任务工具的显式开关（入口读 `ZCODE_ENABLE_TODO_TOOLS` / `ZCODE_ENABLE_TASKS`，
    /// 修复线 F42）：Some(true) 打开，Some(false) 关闭，None 按默认模型（agents.md §7）。
    pub task_tools: Option<bool>,
    /// 入口按环境变量给的上限（cli-args.md §9，修复线 F42）。
    pub limits: Limits,
}

/// 入口按环境变量给的开关（cli-args.md §9.1–§9.3，修复线 F42）：主循环的输出上限与 thinking、Bash 的超时；工作线 F89 加
/// `ENABLE_TOOL_SEARCH`（`request.tool_search`：ToolSearch 工具启用与否、主循环与 `/context` 每一步开不开，tools-more.md
/// §3.2.1）。缺省是都没设。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// 主循环、子代理与压缩摘要的 `max_tokens` 与 thinking（query.md §1.4），ToolSearch 的设置（工作线 F89）。
    pub request: RequestLimits,
    /// Bash 工具（模型的调用与 bash 模式）的缺省与最大超时。
    pub bash: BashTimeouts,
    /// `ZCODE_FORK_SUBAGENT`（对照实现有同义的开关，修复线 L-A，agents.md §8.1.1）：Some(true) 打开 fork
    /// 子代理（`-p` 也开），Some(false) 关掉，None 按形态（交互会话开，`-p` 关）。
    pub fork_subagent: Option<bool>,
    /// `ZCODE_SUBAGENT_STALL_NOTIFY_MS` 的生效值（毫秒，入口已按 Node 的规则读过：至少 10 秒）；None 用 core 的缺省（15 分钟）。
    pub subagent_stall_notify_ms: Option<u64>,
}

pub struct LocalKernel {
    /// 端口；会话的主 env 与 controller 的服务都从 `environments` 取（[`LocalKernel::machine`]；工作线 F131：以前另存一份）。
    ports: Ports,
    defaults: Defaults,
    runner: Arc<dyn QueryRunner>,
    /// 子代理的信号来源（后台子代理的通知、任务清单变化），交给每个会话 actor。
    agents: Arc<dyn AgentSignals>,
    /// 定时任务的唤醒与到期任务（tools-more.md §10.4）；`-p` 不触发，是 `NoCron`。
    cron: Arc<dyn rust_cli_kernel_api::cron::CronSignals>,
    compactor: Arc<dyn Compactor>,
    gate: Arc<PolicyGate>,
    /// skill、MCP 与插件（docs/specs/rust-cli/ext.md）。
    ext: Arc<Ext>,
    /// 会话侧 hooks 与回退事务的执行环境实例（L10，docs/specs/rust-cli/session-lifecycle.md）。
    hooks: Arc<HookEngine>,
    /// agent 类型的来源（context 的清单与 Agent 工具共用）；插件 agent 在插件加载后设置。
    agent_catalog: Arc<AgentCatalog>,
    /// 会话标题的生成：入口在 TUI 下经 `with_titles` 打开（`-p` 不生成，docs/specs/rust-cli/titles.md §2）。
    titles: Option<TitleModel>,
    /// `/context` 的分析（context-usage.md），与主循环共用同一批实例。
    usage: Arc<usage::UsageAnalyzer>,
    /// 每个会话最近一次请求的组成：主循环写（`QueryParts::compositions`），`v4/conversation/contextComposition` 读。
    compositions: Arc<rust_cli_kernel_api::context_composition::CompositionStore>,
    /// 用户输入的 `@` 提及与 bash 模式（tui-input.md §1.1、§2.2）：基础注册表里的 Read 与 Bash。
    inputs: Arc<dyn rust_cli_kernel_api::user_input::UserInputs>,
    /// 操作上下文的工厂（执行环境的实例 + 注入的 Ids，F134）：会话 actor 与 `/export` 用它。
    operations: Operations,
    scope: TaskScope,
    /// 会话表（session-lifecycle.md §3.3.1）：每个会话归谁的唯一来源。
    sessions: OpenSessions,
    /// Fork (W7-6): the process's residency ledger of live workflow runs. A close drains a session's runs through it, and
    /// deletion treats a session with a live run as busy. One per process, shared with the run service.
    residency: Arc<rust_cli_workflow::residency::SessionResidency>,
    /// 关闭时标成关闭中、释放按会话的表（[`Closer`]）。
    closer: Arc<Closer>,
    /// Fork: incognito profiles by session (specs/fork-rust-agent-parity.md, "Incognito sessions"): filled at create
    /// and open, read by every incognito gate.
    incognito: rust_cli_kernel_api::incognito::IncognitoProfiles,
    /// Fork: each session's workspace, recorded at create and open, read by the per-workspace plugin
    /// and MCP views (specs/fork-rust-workspace-plugins-mcp.md).
    workspaces: rust_cli_kernel_api::workspace_key::SessionWorkspaces,
    /// Fork: the per-workspace plugin/MCP layer, awaited where a session's workspace is recorded.
    /// Behind a lock: set at assembly after the kernel exists, read at every session open.
    workspace_layer: std::sync::RwLock<
        std::sync::Arc<dyn rust_cli_kernel_api::workspace_key::WorkspaceLayerHost>,
    >,
    /// 本机跨会话通信（cross-session.md §2.4）：每个会话 actor 共用这一份端口。
    peers: rust_cli_session::PeerDeps,
    /// 父会话关闭之后旧会话的询问入口（进程级，agents.md §4.1.2，工作线 F72）：每个会话 actor 共用这一份。
    detached: Arc<rust_cli_session::DetachedAsks>,
    /// Fork: each queued input runs as its own turn, like the Node desktop agent ([`Extensions::node_desktop`]).
    one_input_per_turn: bool,
    /// Fork (slice 3 layer B): the Host's off-peak port, for the sessions' notification turns.
    off_peak_port: Option<Arc<dyn rust_cli_kernel_api::off_peak::OffPeakPort>>,
    /// Fork: goals run like the Node desktop agent ([`Extensions::node_desktop`]).
    desktop_goals: bool,
    /// Fork: `/fork` while a turn runs, like the Node desktop agent ([`Extensions::node_desktop`]).
    fork_while_running: bool,
    /// Fork: a failed turn holds the queue, like the Node desktop agent ([`Extensions::node_desktop`]).
    error_holds_queue: bool,
    /// Fork: a SessionStart `session_title` and `initial_user_message` apply only outside the Node desktop agent, which reads neither.
    session_start_extras: bool,
    /// Fork: the ACP agents' session config (`setExternalAgentConfigOption`), when the entry runs ACP agents.
    external_agent_configs:
        Option<Arc<dyn rust_cli_kernel_api::external_agent_config::ExternalAgentConfigs>>,
    /// Fork: a typed `/compact [instructions]` runs the manual compaction, like the Node desktop agent ([`Extensions::node_desktop`]).
    typed_compact: bool,
    /// Fork: hook run rows and the blocked-prompt banner, like the Node desktop agent ([`Extensions::node_desktop`]).
    hook_rows: bool,
    /// Fork: the main loop's tool pipeline; MCP App calls are authorized with it (app_tool.rs).
    pipeline: Arc<rust_cli_tools::Pipeline>,
    /// Fork (9.35): the child-session agents, shared with the workflow run service: an actor's turn runs on them.
    workflow_agents: Arc<rust_cli_agents::Agents>,
    /// Fork (specs/fork-rust-project-memory.md, slice 4): the project memory agent the session actors start their extraction
    /// through; only the desktop app-server gives one.
    memory_agents: Option<Arc<dyn rust_cli_kernel_api::memory_agent::ProjectMemoryAgents>>,
}

impl LocalKernel {
    /// 上下文按 TUI 形态组装；`-p` 用 [`LocalKernel::with_context`] 传入 `Surface::Print`。
    pub fn new(ports: Ports, defaults: Defaults) -> Self {
        Self::with_context(ports, defaults, ContextConfig::new(Surface::Interactive))
    }

    /// 任务清单放在内存里（测试、嵌入）；入口 crate 用 [`LocalKernel::with_task_lists`] 接本地存储。
    pub fn with_context(ports: Ports, defaults: Defaults, context: ContextConfig) -> Self {
        Self::with_options(
            ports,
            defaults,
            context,
            CompactConfig::default(),
            Arc::new(MemoryTaskLists::default()),
        )
    }

    /// 同 [`LocalKernel::with_context`]，另给扩展（前端的集成测试接跨会话的端口，cross-session.md §6）。
    pub fn with_context_and_extensions(
        ports: Ports,
        defaults: Defaults,
        context: ContextConfig,
        extensions: Extensions,
    ) -> Self {
        Self::with_extensions(
            ports,
            defaults,
            context,
            CompactConfig::default(),
            Arc::new(MemoryTaskLists::default()),
            extensions,
        )
    }

    /// 另给压缩配置（自动压缩开关、阈值覆盖、Provider 目录；docs/specs/rust-cli/compact.md §2）与
    /// 任务清单（Task v2）的存储（docs/specs/rust-cli/agents.md §7）。
    pub fn with_options(
        ports: Ports,
        defaults: Defaults,
        context: ContextConfig,
        compact: CompactConfig,
        tasks: Arc<dyn TaskListStore>,
    ) -> Self {
        Self::with_extensions(ports, defaults, context, compact, tasks, Extensions::none())
    }

    /// 另给 MCP 传输与扩展配置（docs/specs/rust-cli/ext.md §1）。内核建好后由入口调用
    /// [`LocalKernel::start_extensions`] 开始连接 MCP 服务器。
    pub fn with_extensions(
        ports: Ports,
        defaults: Defaults,
        context: ContextConfig,
        compact: CompactConfig,
        tasks: Arc<dyn TaskListStore>,
        mut extensions: Extensions,
    ) -> Self {
        // Fork (slice 3 layer B): the main loop resolves an off-peak run's ticket through the Host's port.
        let off_peak_port = extensions.off_peak.clone();
        let off_peak_decisions = Arc::new(rust_cli_tools::OffPeakDecisions::default());
        // Fork: an `acp:` selection never reaches a model provider; side callers fail closed (acp::guard).
        let ports = Ports {
            model: Arc::new(acp::ExternalAgentModelGuard { inner: ports.model }),
            ..ports
        };
        let scope = TaskScope::root("rust-cli", |panic| {
            tracing::error!(scope = %panic.scope, task = panic.task, message = %panic.message, "task panicked");
        });
        // 本地执行环境的实例随进程变化（spec §6 规则 3）；hook 命令与工具共用同一个实例。ID 经注入的 Ids
        // （F7，审查 R2-11：以前直接调用 `Uuid::new_v4`）。
        let operations = Operations::new(ports.ids.generation(), ports.ids.clone());
        // 各能力拿会话主 env 的端口：规则文件、记忆、插件、skills 与 git 都跟着主 env（deployment.md §8、§10）。
        let machine = ports.environments.primary_machine();
        // Fork: the one in-memory owner of the sessions' incognito profiles, read by every gate.
        let incognito = rust_cli_kernel_api::incognito::IncognitoProfiles::default();
        // Fork (project memory, slice 3): an incognito session that does not keep `memory` has no memory directory to write.
        if let Some(table) = &extensions.memory_files {
            let profiles = incognito.clone();
            table.set_excluded(Arc::new(move |session| {
                profiles.excludes(
                    session,
                    rust_cli_kernel_api::incognito::IncognitoKey::Memory,
                )
            }));
        }
        // Fork (W7-7a, divergence 55): the incognito automationTools toggle closes the workflow gate of its session,
        // read here from the kernel's own profiles, so every entry point sees the same fact.
        if let Some(gating) = extensions.dynamic_workflow.as_mut() {
            gating.gates = Arc::new(workflow_gate::AutomationGated::new(
                gating.gates.clone(),
                incognito.clone(),
            ));
        }
        // Fork: the one in-memory owner of the sessions' workspaces (specs/fork-rust-workspace-plugins-mcp.md),
        // read by the per-workspace plugin and MCP views.
        let workspaces = rust_cli_kernel_api::workspace_key::SessionWorkspaces::default();
        let hooks = assemble::hooks(
            &ports,
            &operations,
            &incognito,
            extensions.hook_transcripts.clone(),
        );
        let traits = SurfaceTraits::new(
            matches!(context.surface, Surface::Print),
            extensions.streaming_input,
        );
        let late = Arc::new(late::LateCompactor::default());
        let gate = assemble::gate(
            &ports,
            extensions.node_desktop,
            extensions.memory_files.clone(),
        );
        let base = assemble::base_tools(&ports, &defaults, &extensions, (traits, &gate));
        let ext = assemble::ext(
            &ports,
            (&gate, scope.spawner()),
            base.registry.clone(),
            (assemble::ext_config(&extensions), traits),
            (&incognito, &workspaces),
            extensions.app_tools.clone(),
        );
        // Fork (W9b-3, 9.58): the dynamic-workflow gate of each session also withholds the bundled dynamic-workflows skill.
        if let Some(gating) = &extensions.dynamic_workflow {
            ext.skills()
                .set_dynamic_workflow_gates(gating.gates.clone());
        }
        // Fork: the kernel's session opens await this layer host (the ext layer).
        let workspace_layer = ext.workspace_layer().clone();
        // agent 清单（context）与 Agent 工具共用一个目录：插件 agent 设置一次，两处同时看到（L12）。
        let agent_catalog = Arc::new(AgentCatalog::new(
            machine.info().clone(),
            machine.files().clone(),
        ));
        agent_catalog.set_incognito(incognito.clone());
        // Fork (specs/fork-rust-workspace-plugins-mcp.md): a loaded workspace layer replaces the
        // process plugin agent files for that workspace's sessions.
        {
            let layer = ext.workspace_layer().clone();
            agent_catalog.set_workspace_files(Box::new(move |workspace| {
                layer
                    .plugins_of(workspace)
                    .map(|plugins| ext::plugin_agent_files(&plugins))
            }));
        }
        // Fork (specs/fork-rust-workspace-plugins-mcp.md, "As built"): the layer hands an installed set's
        // hooks to the engine for that workspace's key, so the workspace's events run them instead of the
        // process plugin hooks.
        {
            let layer = ext.workspace_layer().clone();
            let engine = hooks.clone();
            layer.set_plugin_hooks_sink(Box::new(move |key, plugins| {
                let (_, plugin_hooks) = ext::plugin_parts(plugins);
                engine.register_workspace_plugins(key, plugin_hooks);
            }));
        }
        if let Some(code) = &extensions.code_intelligence {
            code.set_incognito(incognito.clone());
        }
        if let Some(host) = &extensions.subagent_config {
            agent_catalog.set_host(host.clone());
        }
        if let Some(models) = &extensions.models {
            agent_catalog.set_models(models.clone());
        }
        let assembler = assemble::context(
            &ports,
            context,
            (&agent_catalog, &base, &ext),
            &incognito,
            extensions.code_intelligence.clone(),
            assemble::ContextDesktopPorts {
                memory_roots: extensions.memory_roots.clone(),
                memory_updates: extensions.dream.as_ref().map(|dream| dream.updates.clone()),
                prompt_overrides: extensions.prompt_overrides.clone(),
                reply_language: extensions.reply_language.clone(),
            },
        );
        let sessions = OpenSessions::default();
        // W7-6: the process's one residency ledger, owned with the session table; the close and the deletion read it.
        let residency = Arc::new(rust_cli_workflow::residency::SessionResidency::new());
        let pipeline = assemble::pipeline(&ports, &ext, &gate, &hooks, extensions.node_desktop);
        let mut parts = assemble::query_parts(
            &ports,
            (&assembler, &ext, &gate, &hooks),
            (&late, operations, &pipeline),
            (&defaults, traits, extensions.node_desktop),
            extensions.code_intelligence.clone(),
            extensions
                .off_peak
                .clone()
                .map(|port| (port, off_peak_decisions.clone())),
        );
        // Fork (specs/fork-rust-tool-search-mode.md): the main loop and every subagent loop read the session's Host mode.
        parts.tool_search_modes = extensions.tool_search_modes.clone();
        // Fork (specs/fork-rust-project-memory.md, slice 2): the main loop reads the session's Host memory values too.
        parts.project_memory = extensions.project_memory.clone();
        let agents = Arc::new(assemble::agents(
            &ports,
            (&parts, tasks, &agent_catalog),
            (&late, scope.spawner(), &extensions.peers),
            (&defaults, traits, extensions.node_desktop),
            extensions.off_peak.clone(),
            (
                &incognito,
                &workspaces,
                ext.skills().clone()
                    as Arc<dyn rust_cli_kernel_api::subagent_config::SubagentSkillGrants>,
                extensions.agent_memory_root.clone(),
            ),
            (
                extensions.project_memory.clone(),
                extensions.memory_files.clone(),
            ),
        ));
        // Fork: a subagent reads its root session's tool-search mode and memory switch.
        if let Some(modes) = &extensions.tool_search_modes {
            let catalog = agent_catalog.clone();
            modes.set_roots(Arc::new(move |session| catalog.root_of(session)));
        }
        if let Some(gates) = &extensions.project_memory {
            let catalog = agent_catalog.clone();
            gates.set_roots(Arc::new(move |session| catalog.root_of(session)));
        }
        // Fork: ACP agent processes by session; a session close releases its process.
        let acp_host = extensions.acp.clone().map(|setup| {
            Arc::new(acp::AcpHost::new(
                setup,
                ports.store.clone(),
                (ports.clock.clone(), ports.ids.clone()),
                agents.task_plan_writer(),
                scope.spawner(),
            ))
        });
        // The main loop's requests are measured into the store the kernel reads (the summary loop above keeps its own).
        // The closer forgets a session's record too, so the store must exist before the closer is built.
        let compositions =
            Arc::new(rust_cli_kernel_api::context_composition::CompositionStore::default());
        // Fork: built after the agents so a release also reaches them (their notice forwarders).
        let closer = Arc::new(Closer {
            sessions: Arc::downgrade(&sessions),
            residency: residency.clone(),
            scoped: table::SessionScoped {
                compositions: compositions.clone(),
                context: assembler.clone(),
                read_files: base.read_files.clone(),
                worktrees: base.worktrees.clone(),
                gate: gate.clone(),
                mcp: ext.mcp().clone(),
                workspace_layer: ext.workspace_layer().clone(),
                agents: agents.signals(),
                acp: acp_host.clone().map(|host| acp::AcpRelease { host }),
                agent_catalog: agent_catalog.clone(),
                off_peak: off_peak_decisions,
                tool_search_modes: extensions.tool_search_modes.clone(),
                project_memory: extensions.project_memory.clone(),
                memory_files: extensions.memory_files.clone(),
            },
        });
        // 两处晚绑定（late.rs）：ToolSearch 的目录看 agents 的注册表；任务提醒读 agents 的清单（agents 要用上下文）。
        let tools = agents.registry();
        base.catalog.bind(&tools);
        assembler.bind_tasks(agents.task_reader());
        let usage = Arc::new(usage::UsageAnalyzer {
            model: ports.model.clone(),
            context: assembler.clone(),
            tools: tools.clone(),
            agents: agent_catalog.clone(),
            skills: ext.skills().clone(),
            compact: compact.clone(),
            tool_search: defaults.limits.request.tool_search,
            tool_search_modes: extensions.tool_search_modes.clone(),
        });
        let file_states: Arc<dyn ReadFileStates> = base.read_files.clone();
        let compactor = assemble::compactor(
            &ports,
            (&parts, &tools),
            (file_states, assembler, &hooks),
            compact,
        );
        // 第三处晚绑定：主循环与子循环拿到的压缩器句柄。
        late.bind(compactor.clone());
        let operations = parts.operations.clone();
        let parts = QueryParts {
            tools,
            compositions: compositions.clone(),
            ..parts
        };
        // Fork (slice 4): the memory agent builds its requests with Main's loop parts (the same model, context, tools and
        // limits) and runs its tools through a pipeline of its own.
        let memory_agents: Option<Arc<dyn rust_cli_kernel_api::memory_agent::ProjectMemoryAgents>> =
            match (&extensions.memory_files, &extensions.project_memory) {
                (Some(roots), Some(_)) => Some(Arc::new(memory_agent::MemoryAgents {
                    query: Arc::new(QueryLoop::new(parts.clone())),
                    roots: roots.clone(),
                    directory: extensions.models.clone(),
                    read_files: base.read_files.clone(),
                    copies: std::sync::atomic::AtomicU64::new(0),
                    incognito: incognito.clone(),
                    home: extensions.memory_overrides_home.clone(),
                    environments: ports.environments.clone(),
                    dream: extensions
                        .dream
                        .as_ref()
                        .map(|dream| memory_dream::DreamSupport {
                            store: ports.store.clone(),
                            model_io_dir: dream.model_io_dir.clone(),
                            updates: dream.updates.clone(),
                            clock: ports.clock.clone(),
                            ids: ports.ids.clone(),
                        }),
                })),
                _ => None,
            };
        let main_loop: Arc<dyn QueryRunner> =
            Arc::new(QueryLoop::new(parts).with_off_peak(off_peak_port));
        // Fork: the session's `LSP` tool fact is settled before the run's first tool snapshot.
        let main_loop: Arc<dyn QueryRunner> = match extensions.code_intelligence.clone() {
            Some(code) => Arc::new(lsp_tool::LspToolSettle {
                inner: main_loop,
                code,
            }),
            None => main_loop,
        };
        // Fork: ACP selections run on the agent process (specs/fork-rust-agent-parity.md "ACP external agents").
        let external_agent_configs = acp_host.clone().map(
            |host| -> Arc<dyn rust_cli_kernel_api::external_agent_config::ExternalAgentConfigs> {
                host
            },
        );
        let main_loop: Arc<dyn QueryRunner> = match acp_host {
            Some(host) => Arc::new(acp::ExternalAgentRunner {
                inner: main_loop,
                host,
            }),
            None => main_loop,
        };
        let runner = agents.track(main_loop);
        let detached = Arc::new(rust_cli_session::DetachedAsks::new(
            ports.store.clone(),
            ports.ids.clone(),
        ));
        Self {
            ports,
            defaults,
            runner,
            agents: agents.signals(),
            cron: if traits.interactive {
                base.cron.signals()
            } else {
                Arc::new(rust_cli_kernel_api::cron::NoCron)
            },
            compactor,
            gate,
            ext,
            hooks,
            agent_catalog,
            titles: None,
            usage,
            compositions,
            inputs: base.inputs,
            operations,
            scope,
            sessions,
            residency,
            closer,
            incognito,
            workspaces,
            workspace_layer: std::sync::RwLock::new(workspace_layer),
            peers: extensions.peers,
            detached,
            one_input_per_turn: extensions.node_desktop,
            off_peak_port: extensions.off_peak.clone(),
            desktop_goals: extensions.node_desktop,
            fork_while_running: extensions.node_desktop,
            error_holds_queue: extensions.node_desktop,
            session_start_extras: !extensions.node_desktop,
            external_agent_configs,
            typed_compact: extensions.node_desktop,
            hook_rows: extensions.node_desktop,
            pipeline,
            workflow_agents: agents,
            memory_agents,
        }
    }

    /// Fork: the ACP agents' session config, when the entry runs ACP agents.
    pub fn external_agent_configs(
        &self,
    ) -> Option<Arc<dyn rust_cli_kernel_api::external_agent_config::ExternalAgentConfigs>> {
        self.external_agent_configs.clone()
    }

    /// 加载插件、开始连接 MCP 服务器（不等待连接完成，ext.md §3.3）。插件的 agent 文件交给 agent
    /// 目录、hooks 登记到 hooks 引擎（ext.md §4，L12）；返回时两者都已生效，之后才开会话。
    /// Fork: returns the loaded plugins, for the Node helper's catalog (specs/fork-rust-node-helper.md F3).
    pub async fn start_extensions(&self) -> rust_cli_ext::plugins::Plugins {
        let plugins = self.ext.start().await;
        let (agents, hooks) = ext::plugin_parts(&plugins);
        self.agent_catalog.set_plugins(agents);
        self.hooks.register_plugins(hooks);
        plugins
    }

    /// Fork: the plugin set a session's helper admission resolves (specs/fork-rust-node-helper.md
    /// F3, per-workspace admission): its workspace's loaded layer's set; `None` keeps the process
    /// catalog. Read by the Node helper's session-keyed resolver, which holds this kernel weakly.
    pub fn plugins_for_session(
        &self,
        session: &rust_cli_kernel_api::ids::SessionId,
    ) -> Option<Arc<rust_cli_ext::plugins::Plugins>> {
        self.ext.plugins_for_session(session)
    }

    /// Fork: the plugin set a workspace ROOT's loaded layer admitted (the open-time helper
    /// resolution; the store row names the root, so no session record is needed).
    pub fn plugins_for_workspace(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
    ) -> Option<Arc<rust_cli_ext::plugins::Plugins>> {
        self.ext.workspace_layer().plugins_of(workspace)
    }

    /// `-p` 在第一个请求前的 MCP 等待（ext.md §3.3.1，修复线 F36）：alwaysLoad 的服务器与 prewait，到期就开跑，
    /// 没连上的服务器在后台继续连。
    pub async fn wait_for_extensions(&self) {
        self.ext.wait_for_print().await;
    }

    pub fn ports(&self) -> &Ports {
        &self.ports
    }

    /// Fork (9.30): the process's one residency ledger, shared with the workflow run service, so a run keeps its parent
    /// resident and a session close waits for the run.
    pub fn workflow_residency(&self) -> Arc<rust_cli_workflow::residency::SessionResidency> {
        self.residency.clone()
    }

    /// Fork (9.35): the agents an actor's turn of a workflow run runs on (the same agents the main loop's Agent tool uses).
    pub fn workflow_agents(&self) -> Arc<rust_cli_agents::Agents> {
        self.workflow_agents.clone()
    }

    /// Fork (9.35): the production actor bindings, over the app's session store and its open sessions. `handle` is the
    /// runtime the store is awaited on (the caller passes its own, so no construction depends on the calling thread). The
    /// port blocks on the store (`Handle::block_on`), so it is called off that runtime's worker threads.
    pub fn workflow_bindings(
        &self,
        handle: tokio::runtime::Handle,
    ) -> Arc<dyn workflow_owner::ActorBindingsPort> {
        Arc::new(workflow_bindings::SessionBindings::new(
            self.ports.store.clone(),
            self.sessions.clone(),
            handle,
            self.defaults.mode,
        ))
    }

    /// 会话的主 env（注册表的 `primary_machine()`）：会话、`/cd`、`/diff`、导出、项目清单、`@` 清单都在它上面。
    fn machine(&self) -> MachineEnv {
        self.ports.environments.primary_machine()
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "metering_tests.rs"]
mod metering_tests;

#[cfg(test)]
#[path = "closing_tests.rs"]
mod closing_tests;

#[cfg(test)]
#[path = "adopt_tests.rs"]
mod adopt_tests;

#[cfg(test)]
#[path = "presence_tests.rs"]
mod presence_tests;

#[cfg(test)]
#[path = "session_allow_tests.rs"]
mod session_allow_tests;
