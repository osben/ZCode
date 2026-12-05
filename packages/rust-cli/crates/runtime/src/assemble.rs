//! 内核组装的各步（`LocalKernel::with_extensions` 调它们，docs/specs/rust-cli/architecture.md §2）。
//!
//! 工作线 F131：以前 `with_extensions` 一个函数 311 行，10 天里被 16 个提交在中间插行；现在每一步一个函数、返回有名字的
//! 结构，会话形态推出的开关一次算进 [`SurfaceTraits`]。组装的顺序与产物不变（三处晚绑定见 `late.rs`）。

use std::sync::Arc;

use rust_cli_agents::{AgentCatalog, Agents, AgentsConfig, AgentsPorts, StallConfig, TaskTools};
use rust_cli_base::Spawner;
use rust_cli_compact::{CompactConfig, CompactPorts, Compaction, DenyTools, Disabled};
use rust_cli_context::{ContextConfig, ContextPorts, PromptAssembler};
use rust_cli_ext::{Ext, ExtPorts};
use rust_cli_hooks::{HookEngine, HookPorts};
use rust_cli_kernel_api::agents::TaskListStore;
use rust_cli_kernel_api::env::Operations;
use rust_cli_kernel_api::orchestration::{Compactor, ToolRegistry};
use rust_cli_kernel_api::peers::ModeClass;
use rust_cli_kernel_api::tool::ReadFileStates;
use rust_cli_kernel_api::user_input::UserInputs;
use rust_cli_policy::PolicyGate;
use rust_cli_query::{QueryLoop, QueryParts};
use rust_cli_tools::{
    BashSettings, BashTool, CronBoard, Pipeline, ReadFileState, ToolCatalog, WorktreeBoard,
};

use crate::late::LateCompactor;
use crate::{Defaults, Extensions, Ports, agents, listings, permissions};

/// 由会话形态推出的开关：组装时算一次，各能力只看开关，不看形态（app-protocol.md §9.3）。`-p` 与 stream-json 是非交互，
/// 其余是交互（TUI、App）。以前这些分支散在 `with_extensions` 的 9 处。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SurfaceTraits {
    /// 非交互：主线程的断流续写、Bash 后台命令的期限（shell-permissions.md §1.1）、MCP 的 print 会话规则（ext.md §3.3.3）。
    pub(crate) non_interactive: bool,
    /// 交互工具（AskUserQuestion 等）能问用户；子代理跑完、还有后台子代理时停放等通知（agents.md §5.1）；后台子代理
    /// 能询问（agents.md §4.1.1）；fork 子代理缺省开（环境变量可以改，agents.md §8.1.1）；定时任务会触发（tools-more.md §10.4）。
    pub(crate) interactive: bool,
    /// Monitor 的上限按会话（30 分钟）算：交互会话或 stream-json 输入；单次的 `-p` 是 10 分钟（tools-more.md §19）。
    pub(crate) monitor_session_cap: bool,
}

impl SurfaceTraits {
    pub(crate) fn new(non_interactive: bool, streaming_input: bool) -> Self {
        Self {
            non_interactive,
            interactive: !non_interactive,
            monitor_session_cap: !non_interactive || streaming_input,
        }
    }
}

/// 会话侧 hooks 与回退事务的执行环境实例：hook 命令在主 env 上跑，与工具共用同一个实例（`operations` 的 generation）。配置快照由入口层
/// 组装后经 `HookEngine::replace` 交进来（hooks.md §2.2）。
pub(crate) fn hooks(
    ports: &Ports,
    operations: &Operations,
    incognito: &rust_cli_kernel_api::incognito::IncognitoProfiles,
    transcripts: Option<Arc<dyn rust_cli_kernel_api::hooks::HookTranscripts>>,
) -> Arc<HookEngine> {
    let machine = ports.environments.primary_machine();
    Arc::new(
        HookEngine::new(HookPorts {
            commands: machine.commands().clone(),
            shell: machine.shell().clone(),
            ids: ports.ids.clone(),
            model: Some(ports.model.clone()),
            http: None,
            operations: operations.clone(),
            // 大输出与工具结果落在同一个存储（hooks.md §4.5，修复线 F15）。
            artifacts: ports.artifacts.clone(),
            node_stdin: transcripts.map(|transcripts| rust_cli_hooks::NodeStdinPorts {
                transcripts,
                clock: ports.clock.clone(),
            }),
            clock: ports.clock.clone(),
        })
        .with_incognito(incognito.clone()),
    )
}

/// 一个判决链实例：工具注册（Edit / Write 的先读规则）与执行管线共用，会话内“总是允许”的规则因此对两边都生效。规则
/// 快照由入口层接入配置后替换；“总是允许”落库后从会话存储读回 LocalSettings 层（shell-permissions.md §5）。
pub(crate) fn gate(
    ports: &Ports,
    node_desktop: bool,
    memory_files: Option<Arc<rust_cli_kernel_api::memory_files::MemoryFileRootTable>>,
) -> Arc<PolicyGate> {
    let gate = PolicyGate::default()
        .with_node_plan_mode(node_desktop)
        .with_local_rules(Arc::new(permissions::StoredRules(ports.store.clone())));
    // Fork (project memory, slice 3): Node's `memory.file.markdown` allow rule.
    Arc::new(match memory_files {
        Some(table) => gate.with_memory_roots(table),
        None => gate,
    })
}

/// 基础工具与它们共用的状态。
pub(crate) struct BaseTools {
    /// 文件与搜索（L3）、Bash（L4）、交互与 Web 工具（L11a）等；Skill 与 MCP 工具由 ext 加在后面（L9），Agent 等由
    /// agents 再加（L7）。
    pub(crate) registry: Arc<dyn ToolRegistry>,
    /// ToolSearch 与延迟工具清单看的主线程注册表，建好之后绑定（tools-more.md §3.4）。
    pub(crate) catalog: Arc<ToolCatalog>,
    /// 会话内定时任务（L11b）：任务表在这里，触发由会话 actor 在空闲时取走。
    pub(crate) cron: CronBoard,
    /// 文件工具、Bash 与压缩共用的 readFileState（compact.md §3.4）；关闭会话时也释放它。
    pub(crate) read_files: Arc<ReadFileState>,
    pub(crate) worktrees: Arc<WorktreeBoard>,
    /// 用户输入的 `@` 提及与 bash 模式（tui-input.md §1.1、§2.2）：基础注册表里的 Read 与 Bash。
    pub(crate) inputs: Arc<dyn UserInputs>,
}

/// Bash 的进程级设置（shell-permissions.md §1.1，F132 的 T12）：模型的 Bash 与 bash 模式共用这一份。
/// `BASH_*_TIMEOUT_MS` 的缺省与上限（cli-args.md §9.3，修复线 F42），stream-json 输入时后台命令的缺省期限是
/// max(1800000, 前台缺省)（headless.md §6.1）；后台命令的期限只在 `-p`（修复线 F9）；进程启动时是 bypass 类别时描述
/// 去掉“不要用 cat”一行（§4.9，修复线 F43）；Monitor 开着时描述多一句、前台长 `sleep` 拦下（tools-more.md §19.9）。
fn bash_settings(
    defaults: &Defaults,
    extensions: &Extensions,
    traits: SurfaceTraits,
) -> BashSettings {
    BashSettings {
        timeouts: if extensions.streaming_input {
            defaults.limits.bash.with_streaming_input()
        } else {
            defaults.limits.bash
        },
        background_deadline: traits.non_interactive,
        bash_first_trimmed: ModeClass::of(defaults.mode) == ModeClass::Bypass,
        monitor: extensions.monitor,
        // Fork (node_desktop): only the app-server runs like the Node desktop agent.
        node_desktop: extensions.node_desktop,
    }
}

/// Fork: the local cron's store. Under the Host's automation port the Host schedules, so the local cron gets none even
/// when an embedder passes one: persisted local jobs never fire beside the Host's (specs/fork-rust-automations.md).
pub(crate) fn cron_store(
    extensions: &Extensions,
) -> Option<Arc<dyn rust_cli_kernel_api::cron_store::CronStore>> {
    match extensions.automation {
        Some(_) => None,
        None => extensions.cron_store.clone(),
    }
}

/// Fork: the extension config with `host_automations` derived from the automation port, the one place both are known,
/// so the builtin `/loop` is hidden exactly when the Cron tools are the Host's.
pub(crate) fn ext_config(extensions: &Extensions) -> rust_cli_ext::ExtConfig {
    rust_cli_ext::ExtConfig {
        host_automations: extensions.automation.is_some(),
        // The desktop agent re-reads its process root at each session open (specs/fork-rust-helper-plugins-live.md).
        process_reread: extensions.node_desktop,
        lazy_process_mcp: extensions.node_desktop,
        ..extensions.config.clone()
    }
}

/// 基础工具的注册表（tools 的工具，ext 与 agents 之前的那一层）。
pub(crate) fn base_tools(
    ports: &Ports,
    defaults: &Defaults,
    extensions: &Extensions,
    (traits, gate): (SurfaceTraits, &Arc<PolicyGate>),
) -> BaseTools {
    // `ENABLE_TOOL_SEARCH` 为关时 ToolSearch 不启用（工作线 F89，tools-more.md §3.2.1）。
    let catalog = Arc::new(ToolCatalog::new(defaults.limits.request.tool_search));
    let cron = CronBoard::new(ports.clock.clone(), cron_store(extensions));
    // Read 整读 PDF 前按会话当前模型的生效配置查 `supports_pdf`（tools-files.md §1.5，修复线 F24）。
    let side_model = || rust_cli_tools::SideModel {
        model: ports.model.clone(),
        selection: defaults.selection.clone(),
    };
    let builtin = if extensions.node_desktop {
        // Fork (node_desktop): Read falls back to Node's partial view, with the `read_truncation_notice` batch
        // attachment.
        rust_cli_tools::builtin_desktop(
            gate.clone(),
            Some(side_model()),
            extensions.code_intelligence.clone(),
            ports.ids.clone(),
            extensions
                .memory_files
                .clone()
                .map(|table| table as Arc<dyn rust_cli_kernel_api::memory_files::MemoryFileRoots>),
        )
    } else {
        rust_cli_tools::builtin_with_code(
            gate.clone(),
            Some(side_model()),
            extensions.code_intelligence.clone(),
        )
    };
    let read_files: Arc<ReadFileState> = builtin.file_state().cloned().unwrap_or_default();
    let worktrees = Arc::new(WorktreeBoard::default());
    // Monitor（工作线 F83，tools-more.md §19）：单次的 `-p` 上限 10 分钟，其余 30 分钟。
    let monitor: Vec<Arc<dyn rust_cli_kernel_api::tool::Tool>> = if extensions.monitor {
        let tool = rust_cli_tools::MonitorTool::new().with_session_cap(traits.monitor_session_cap);
        vec![Arc::new(tool)]
    } else {
        Vec::new()
    };
    let bash = bash_settings(defaults, extensions, traits);
    // Fork: under the desktop Host the Cron tools are Node's, scheduling in the Host's store.
    let cron_tools = match &extensions.automation {
        Some(port) => rust_cli_tools::automation_tools(port.clone()),
        None => rust_cli_tools::cron_tools(&cron, extensions.monitor),
    };
    // Fork: only where a Host serves `topic/resource/read` (specs/fork-rust-topic-resource.md).
    let topic: Vec<Arc<dyn rust_cli_kernel_api::tool::Tool>> = match &extensions.topic_resources {
        Some(resources) => vec![Arc::new(rust_cli_tools::ReadTopicResourceTool::new(
            ports.store.clone(),
            resources.clone(),
        ))],
        None => Vec::new(),
    };
    let registry: Arc<dyn ToolRegistry> = Arc::new(
        builtin
            .with_search_opt_in(defaults.search_tools)
            // 读文件的命令记进文件工具的同一份 readFileState（tools-files.md §4.2）。
            .with_leading(Arc::new(
                BashTool::new(bash).with_file_state(read_files.clone()),
            ))
            .with_tools(rust_cli_tools::interaction_tools(
                &catalog,
                traits.interactive,
                ports.ids.clone(),
            ))
            .with_tools(rust_cli_tools::web_tools(side_model(), ports.clock.clone()))
            .with_tools(cron_tools)
            // `/loop` 动态模式的自定节奏（L17，tools-more.md §17.2）：默认注册、不延迟。
            .with_tools(vec![Arc::new(rust_cli_tools::ScheduleWakeupTool::new(
                &cron,
            ))])
            .with_tools(monitor)
            .with_tools(vec![Arc::new(rust_cli_tools::ReportFindingsTool::new())])
            .with_tools(topic)
            .with_tools(rust_cli_tools::worktree_tools(&worktrees)),
    );
    // Fork (W7-1): the dynamic-workflow tools reach a session only through its recorded gate (`GatedRegistry`). With no
    // gate source none are registered, so the gate stays closed by default.
    let registry: Arc<dyn ToolRegistry> = match &extensions.dynamic_workflow {
        Some(gating) => Arc::new(crate::workflow_gate::GatedRegistry::new(
            registry,
            gating.gates.clone(),
            gating.tools.clone(),
        )),
        None => registry,
    };
    // Fork (specs/fork-rust-tool-search-mode.md): ToolSearch and DeferredToolCall reach a session only through its Host mode.
    let registry: Arc<dyn ToolRegistry> = match &extensions.tool_search_modes {
        Some(modes) => Arc::new(crate::search_gate::SearchGated::new(
            registry,
            modes.clone(),
        )),
        None => registry,
    };
    // 用户输入的提及与 bash 模式用基础注册表里的 Read 与 Bash（与模型的调用共用 readFileState 与 shell 状态）。
    let inputs: Arc<dyn UserInputs> = Arc::new(rust_cli_tools::UserInputTools::new(
        registry.as_ref(),
        gate.clone(),
        bash,
    ));
    BaseTools {
        registry,
        catalog,
        cron,
        read_files,
        worktrees,
        inputs,
    }
}

/// skill、MCP 与插件（ext.md §1）：工具加在基础注册表之后；绑定到远端机器的 MCP 服务器经注册表取那台机器的管道（R5，
/// remote-exec.md §22.6）。
pub(crate) fn ext(
    ports: &Ports,
    (gate, spawner): (&Arc<PolicyGate>, Spawner),
    base: Arc<dyn ToolRegistry>,
    (config, traits): (rust_cli_ext::ExtConfig, SurfaceTraits),
    (incognito, sessions): (
        &rust_cli_kernel_api::incognito::IncognitoProfiles,
        &rust_cli_kernel_api::workspace_key::SessionWorkspaces,
    ),
    app_tools: Option<Arc<dyn rust_cli_kernel_api::app_tool::AppToolHost>>,
) -> Arc<Ext> {
    let machine = ports.environments.primary_machine();
    let ext = Arc::new(Ext::new(
        ExtPorts {
            info: machine.info().clone(),
            files: machine.files().clone(),
            ids: ports.ids.clone(),
            gate: gate.clone(),
            mcp: machine.mcp().clone(),
            machines: Some(ports.environments.clone()),
            spawner,
            clock: ports.clock.clone(),
            incognito: incognito.clone(),
            sessions: sessions.clone(),
            app_tools,
        },
        base,
        config,
    ));
    ext.set_print_session(traits.non_interactive);
    ext
}

/// Fork: the desktop app-server's ports of the context assembler (project memory, the dream's reminders, the persisted prompt
/// overrides). All None in the TUI and `-p`.
#[derive(Default)]
pub(crate) struct ContextDesktopPorts {
    pub(crate) memory_roots: Option<Arc<dyn rust_cli_kernel_api::project_memory::MemoryRoots>>,
    pub(crate) memory_updates: Option<Arc<rust_cli_kernel_api::dream::MemoryUpdates>>,
    pub(crate) prompt_overrides:
        Option<Arc<dyn rust_cli_kernel_api::prompt_overrides::PromptOverrides>>,
    pub(crate) reply_language:
        Option<Arc<dyn rust_cli_kernel_api::reply_language::ReplyLanguageSource>>,
}

/// 上下文组装（context.md）：agent 清单由 agents 给出（L7），延迟工具由 ToolCatalog 给出（L11a），skill 清单与 MCP
/// instructions 由 ext 给出（L9）。读过的文件被改动（tools-files.md §4.1）用文件工具的同一份 readFileState，远端机器上
/// 读过的文件每台每步一次批量 stat（R3，remote-exec.md §20.7.4）；连上、断开远端机器时发机器清单提醒（§20.5.3）。
pub(crate) fn context(
    ports: &Ports,
    config: ContextConfig,
    (agent_catalog, tools, ext): (&Arc<AgentCatalog>, &BaseTools, &Ext),
    incognito: &rust_cli_kernel_api::incognito::IncognitoProfiles,
    code: Option<Arc<dyn rust_cli_kernel_api::lsp::CodeIntelligence>>,
    desktop: ContextDesktopPorts,
) -> Arc<PromptAssembler> {
    let ContextDesktopPorts {
        memory_roots,
        memory_updates,
        prompt_overrides,
        reply_language,
    } = desktop;
    let machine = ports.environments.primary_machine();
    let assembler = PromptAssembler::new(
        ContextPorts {
            info: machine.info().clone(),
            files: machine.files().clone(),
            shell: machine.shell().clone(),
            git: machine.git().clone(),
            clock: ports.clock.clone(),
            ids: ports.ids.clone(),
            listings: Arc::new(listings::CombinedListings(vec![
                agent_catalog.clone(),
                tools.catalog.clone(),
                ext.listings(),
            ])),
        },
        config,
    )
    .with_changed_files(Arc::new(
        rust_cli_tools::FileChanges::new(tools.read_files.clone(), machine.files().clone())
            .with_machines(ports.environments.clone()),
    ))
    .with_machines(ports.environments.clone())
    .with_incognito(incognito.clone())
    .with_code_intelligence(code);
    // Fork (specs/fork-rust-project-memory.md, slice 2): the desktop app-server's project memory profile; the announced
    // index is recorded in the same readFileState the file tools use.
    let assembler = match memory_roots {
        Some(roots) => assembler.with_memory_roots(roots).with_read_seed(Arc::new(
            crate::memory_seed::IndexSeed(tools.read_files.clone()),
        )),
        None => assembler,
    };
    let assembler = match memory_updates {
        Some(updates) => assembler.with_memory_updates(updates),
        None => assembler,
    };
    let assembler = match prompt_overrides {
        Some(overrides) => assembler.with_prompt_overrides(overrides),
        None => assembler,
    };
    let assembler = match reply_language {
        Some(source) => assembler.with_reply_language(source),
        None => assembler,
    };
    Arc::new(assembler)
}

/// 管线直接拿判决链（F125：缺陷 D1 是以前包在外面的一层漏转发了“只批准这一次”）；按调用的 `machine` 选机器
/// （R3，remote-exec.md §20.6）。Fork: the kernel keeps this instance for MCP App calls
/// (specs/fork-rust-node-helper.md F3, `helper/authorizeAppTool`), so they pass the same checks as the model's.
pub(crate) fn pipeline(
    ports: &Ports,
    ext: &Ext,
    gate: &Arc<PolicyGate>,
    hooks: &Arc<HookEngine>,
    node_desktop: bool,
) -> Arc<Pipeline> {
    let pipeline = Pipeline::new(gate.clone(), hooks.clone())
        .with_machines(ports.environments.clone())
        .with_incognito(ext.incognito_tools())
        // Fork (node_desktop): tool hook contexts after the tool result, like Node.
        .with_node_hooks(node_desktop)
        // Fork (node_desktop): the call's hook dispatches travel back for the executor to report (HK-UP-01).
        .with_hook_rows(node_desktop);
    // Fork (node_desktop): a permission ask gets its id before its hooks run (Node's `requestId`).
    Arc::new(if node_desktop {
        pipeline.with_interaction_ids(ports.ids.clone())
    } else {
        pipeline
    })
}

/// 主循环用到的能力。工具是 ext 的注册表外面去掉整个工具被 deny 的（tools-files.md §1.1.1，工作线 F69）：主线程、子代理、
/// 延迟清单与压缩摘要都从这一层往外取；agents 建好后主线程换成它的注册表。压缩器先交出“稍后接上”的句柄（late.rs）。
pub(crate) fn query_parts(
    ports: &Ports,
    (context, ext, gate, hooks): (
        &Arc<PromptAssembler>,
        &Ext,
        &Arc<PolicyGate>,
        &Arc<HookEngine>,
    ),
    (late, operations, pipeline): (&Arc<LateCompactor>, Operations, &Arc<Pipeline>),
    (defaults, traits, node_desktop): (&Defaults, SurfaceTraits, bool),
    code: Option<Arc<dyn rust_cli_kernel_api::lsp::CodeIntelligence>>,
    off_peak: Option<(
        Arc<dyn rust_cli_kernel_api::off_peak::OffPeakPort>,
        Arc<rust_cli_tools::OffPeakDecisions>,
    )>,
) -> QueryParts {
    // Fork: the off-peak tools are offered per session, only where the Host serves `offPeak/*` and has them on for
    // that session (specs/fork-rust-session-context-gaps.md, item 4).
    let base: Arc<dyn ToolRegistry> = match off_peak {
        Some((port, decisions)) => Arc::new(rust_cli_tools::OffPeakTools::new(
            ext.registry(),
            port,
            ext.incognito_tools(),
            decisions,
        )),
        None => ext.registry(),
    };
    QueryParts {
        model: ports.model.clone(),
        context: context.clone(),
        tools: Arc::new(rust_cli_tools::PolicyFiltered::new(
            match code {
                // Fork: the `LSP` tool sits under the deny filter, offered per session (specs/fork-rust-lsp.md).
                Some(code) => Arc::new(rust_cli_tools::LspTools::new(base, code)),
                None => base,
            },
            gate.clone(),
        )),
        // One pipeline for model calls and MCP App authorizations (pipeline_authorize.rs); see `pipeline`.
        executor: pipeline.clone(),
        compactor: late.clone(),
        hooks: hooks.clone(),
        ids: ports.ids.clone(),
        clock: ports.clock.clone(),
        machines: ports.environments.clone(),
        artifacts: ports.artifacts.clone(),
        operations,
        non_interactive: traits.non_interactive,
        // Fork (node_desktop): Node's Stop continuation cap (specs/fork-rust-agent-parity.md "Stop continuation cap").
        limits: rust_cli_query::RequestLimits {
            stop_continuations: if node_desktop {
                rust_cli_query::StopContinuations::NodeTurn
            } else {
                rust_cli_query::StopContinuations::Consecutive
            },
            // Fork (node_desktop): a batch's tool hook contexts after its last result, like Node.
            tool_hook_contexts: if node_desktop {
                rust_cli_query::ToolHookContexts::NodeBatch
            } else {
                rust_cli_query::ToolHookContexts::PerCall
            },
            // Fork (node_desktop): the run reports its Stop / SubagentStop dispatches (HK-UP-01 hook rows).
            hook_rows: node_desktop,
            ..defaults.limits.request
        },
        // Replaced by the main loop's store where the parts are bound (runtime lib.rs); child loops keep this one.
        compositions: Default::default(),
        tool_search_modes: None,
        project_memory: None,
    }
}

/// 子代理与任务清单（工作线 L7）：主线程的工具注册表换成 agents 的（基础工具 + Agent 等），主循环包一层运行登记；子循环
/// 由 `LoopFactory` 用同一套能力组装。只读查看的子代理快照算 ctx 与上下文提示时用同一个压缩器（修复线 F112）。
pub(crate) fn agents(
    ports: &Ports,
    (parts, tasks, agent_catalog): (&QueryParts, Arc<dyn TaskListStore>, &Arc<AgentCatalog>),
    (late, spawner, peers): (&Arc<LateCompactor>, Spawner, &rust_cli_session::PeerDeps),
    (defaults, traits, node_desktop): (&Defaults, SurfaceTraits, bool),
    off_peak: Option<Arc<dyn rust_cli_kernel_api::off_peak::OffPeakPort>>,
    (incognito, sessions, skill_grants, agent_memory_root): (
        &rust_cli_kernel_api::incognito::IncognitoProfiles,
        &rust_cli_kernel_api::workspace_key::SessionWorkspaces,
        Arc<dyn rust_cli_kernel_api::subagent_config::SubagentSkillGrants>,
        Option<std::path::PathBuf>,
    ),
    (project_memory, memory_files): (
        Option<Arc<rust_cli_kernel_api::project_memory::ProjectMemoryGates>>,
        Option<Arc<rust_cli_kernel_api::memory_files::MemoryFileRootTable>>,
    ),
) -> Agents {
    Agents::new(
        AgentsPorts {
            store: ports.store.clone(),
            ids: ports.ids.clone(),
            clock: ports.clock.clone(),
            machines: ports.environments.clone(),
            tasks,
            store_queries: ports.store.clone(),
            queries: Arc::new(agents::LoopFactory {
                parts: parts.clone(),
            }),
            context: parts.context.clone(),
            compactor: late.clone(),
            catalog: agent_catalog.clone(),
            spawner,
            sessions: sessions.clone(),
            skill_grants,
            peers: peers.port.clone(),
            operations: parts.operations.clone(),
            incognito: incognito.clone(),
            off_peak,
            project_memory,
            memory_files,
        },
        parts.tools.clone(),
        AgentsConfig {
            agent_memory_root,
            task_tools: match defaults.task_tools {
                Some(true) => TaskTools::On,
                Some(false) => TaskTools::Off,
                None => TaskTools::ByDefaultModel(defaults.selection.clone()),
            },
            keep_alive: traits.interactive,
            // 修复线 F67：交互界面里后台子代理也能询问（agents.md §4.1.1）。
            background_prompts: traits.interactive,
            // 修复线 L-A：交互会话缺省打开 fork 子代理，`-p` 关；环境变量可以改（agents.md §8.1.1）。
            // Fork (node_desktop): the Node desktop agent has no fork subagent (an explicit setting still wins).
            fork: defaults
                .limits
                .fork_subagent
                .unwrap_or(traits.interactive && !node_desktop),
            // Fork (node_desktop): Node's TaskOutput only on the app-server's agent.
            node_desktop,
            // 无进展提醒：`ZCODE_SUBAGENT_STALL_NOTIFY_MS`（入口已读）；没设时用 core 的缺省。
            stall: StallConfig::new(defaults.limits.subagent_stall_notify_ms, None),
        },
    )
}

/// 压缩器（compact.md §3.2）：摘要请求的子循环用同一个上下文与主线程的工具清单（共享缓存前缀），工具一律拒绝，自己不再
/// 压缩。压缩时清空的 readFileState 与文件工具是同一份（§3.4）。
pub(crate) fn compactor(
    ports: &Ports,
    (parts, tools): (&QueryParts, &Arc<dyn ToolRegistry>),
    (files, context, hooks): (
        Arc<dyn ReadFileStates>,
        Arc<PromptAssembler>,
        &Arc<HookEngine>,
    ),
    compact: CompactConfig,
) -> Arc<dyn Compactor> {
    let summary = QueryLoop::new(QueryParts {
        executor: Arc::new(DenyTools),
        tools: tools.clone(),
        compactor: Arc::new(Disabled),
        ..parts.clone()
    });
    Arc::new(Compaction::new(
        CompactPorts {
            runner: Arc::new(summary),
            tools: tools.clone(),
            files,
            context,
            hooks: hooks.clone(),
            ids: ports.ids.clone(),
            machines: ports.environments.clone(),
            artifacts: ports.artifacts.clone(),
            operations: parts.operations.clone(),
        },
        compact,
    ))
}
