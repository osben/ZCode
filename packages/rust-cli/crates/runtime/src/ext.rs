//! skill、MCP 与插件的入口配置（docs/specs/rust-cli/ext.md §1、§6）；清单来源的合并见 listings.rs。
//! 插件的 agent 与 hooks 在这里转成 agents 与 hooks 的类型（ext.md §4）。

use std::sync::Arc;

use rust_cli_agents::PluginAgentFile;
use rust_cli_ext::Plugins;
use rust_cli_hooks::PluginHooks;
use rust_cli_kernel_api::automation::AutomationPort;
use rust_cli_kernel_api::cron_store::CronStore;
use rust_cli_kernel_api::lsp::CodeIntelligence;
use rust_cli_kernel_api::off_peak::OffPeakPort;
use rust_cli_kernel_api::topic_resource::TopicResources;

pub use rust_cli_ext::ExtConfig;

/// 入口层给内核的扩展配置：配置快照与持久定时任务的存储。MCP 传输在机器上（`MachineEnv::mcp()`，经 `Ports` 的注册表，
/// remote-exec.md §15.8.1）。
#[derive(Clone)]
pub struct Extensions {
    pub config: ExtConfig,
    /// 持久定时任务的存储（入口给本地的 `LocalCronStore`，第二阶段在 App 下换成 App 的实现；tools-more.md
    /// §16.2）。随任务表一起建好（F11，审查 R1-13：原来内核建好后再经 `with_cron_store` 装上）；None 时没有
    /// 持久任务（测试、嵌入）。`-p` 也给：CronCreate `durable: true` 照常写文件，只是不调度。
    pub cron_store: Option<Arc<dyn CronStore>>,
    /// 本机跨会话通信（docs/specs/rust-cli/cross-session.md §2.4）：入口给本地的 `LocalPeers`；缺省关闭。
    pub peers: rust_cli_session::PeerDeps,
    /// `-p` 的输入是 stream-json（不是单次的 print 会话，headless.md §6.1，修复线 F39）：Bash 后台命令的
    /// 缺省期限是 1800000。
    pub streaming_input: bool,
    /// Monitor 开着（工作线 F83，tools-more.md §19.1）：注册 Monitor，Bash 与 CronCreate 的描述随之变，Bash 拦前台的
    /// 长 `sleep`。产品缺省开，由入口给（只给测试用的变量关掉，Windows 上要有 Git Bash）；这里缺省关（测试与嵌入）。
    pub monitor: bool,
    /// Fork: the Node desktop agent's semantics (plan mode boundary `PolicyGate::with_node_plan_mode`, one queued input per
    /// turn); the app-server turns it on.
    pub node_desktop: bool,
    /// Fork: the desktop Host's automation store (specs/fork-rust-automations.md, slice 2). When set, the Cron tools
    /// are Node's five sending to it instead of this process's cron, the local cron gets no store whatever `cron_store`
    /// says (nothing fires twice), and `/loop` is hidden (`ExtConfig::host_automations` is derived from it);
    /// ScheduleWakeup is unchanged.
    pub automation: Option<Arc<dyn AutomationPort>>,
    /// Fork: the Host's off-peak store (specs/fork-rust-automations.md, slice 3). `Some` registers OffPeakCreate and
    /// OffPeakList; the app-server gives it, and the tools answer `enabled` per session through the port.
    pub off_peak: Option<Arc<dyn OffPeakPort>>,
    /// Fork: the Host's topic resources (specs/fork-rust-topic-resource.md); `Some` registers `ReadTopicResource`. Only
    /// the app-server gives it.
    pub topic_resources: Option<Arc<dyn TopicResources>>,
    /// Fork F3b(b): the Node helper's app-provided tools (specs/fork-rust-node-helper.md); None without a helper.
    pub app_tools: Option<Arc<dyn rust_cli_kernel_api::app_tool::AppToolHost>>,
    /// Fork: ACP external agents (the app-server gives it; specs/fork-rust-agent-parity.md "ACP external agents").
    /// None: an `acp:` selection runs on the query loop like any provider.
    pub acp: Option<crate::acp::AcpSetup>,
    /// Fork: the language-server runtime (specs/fork-rust-lsp.md "Runtime"): Read, Edit and Write report to it and the
    /// context builder asks it for the post-edit diagnostics. Only the app-server gives it.
    pub code_intelligence: Option<Arc<dyn CodeIntelligence>>,
    /// Fork: the Host's subagent snapshot (specs/fork-rust-subagent-runtime-config.md); only the desktop app-server
    /// gives one. None: the agent files apply.
    pub subagent_config:
        Option<Arc<dyn rust_cli_kernel_api::subagent_config::SubagentConfigSource>>,
    /// Fork: the Host's per-session tool-search mode (specs/fork-rust-tool-search-mode.md); only the desktop
    /// app-server gives it. None: the process setting (`ENABLE_TOOL_SEARCH`) applies.
    pub tool_search_modes: Option<Arc<rust_cli_kernel_api::tool_search_mode::ToolSearchModes>>,
    /// Fork (specs/fork-rust-project-memory.md, slice 1): the Host's per-session memory switch; only the desktop
    /// app-server gives it. A subagent's persistent memory root is offered only while the switch is on. None: no Host
    /// switch (the TUI and `-p`).
    pub project_memory: Option<Arc<rust_cli_kernel_api::project_memory::ProjectMemoryGates>>,
    /// Fork (specs/fork-rust-project-memory.md, slice 3): the memory directory each session's Write and Edit may use (the
    /// `memory.file.markdown` allow rule and the `originSessionId` stamp read it). The embedder gives a table only where
    /// project memory may exist, which excludes a primary environment that is not local (section 7 of the spec): a remote
    /// path is not the agent's storage. The app-server's table answers the project root from its live gate (the table's
    /// fallback); a subagent child registers its own root itself, and a close forgets a session's entry. None: no such rule
    /// (the TUI and `-p`).
    pub memory_files: Option<Arc<rust_cli_kernel_api::memory_files::MemoryFileRootTable>>,
    /// Fork (slice 2): the project memory profile of the main sessions' context (root, Host flags, guidance override per
    /// session); only the desktop app-server gives it. None: the process wide auto-memory directory of the config applies.
    pub memory_roots: Option<Arc<dyn rust_cli_kernel_api::project_memory::MemoryRoots>>,
    /// Fork (slice 4): the user's home, where the `memory-extraction` override file lives. With `memory_files` it makes the
    /// session actors run Node's extraction after a successful turn; None reads no override.
    pub memory_overrides_home: Option<std::path::PathBuf>,
    /// Fork (specs/fork-rust-communication-prompt.md): the persisted `communication` prompt override of the main sessions,
    /// frozen per session; only the desktop app-server gives it. None: no override is read.
    pub prompt_overrides: Option<Arc<dyn rust_cli_kernel_api::prompt_overrides::PromptOverrides>>,
    /// Fork (specs/fork-rust-reply-language.md): the Host's agent reply language, read on every collection of a main
    /// session's input attachments; only the desktop app-server gives it. None: no read, no `language` reminder.
    pub reply_language: Option<Arc<dyn rust_cli_kernel_api::reply_language::ReplyLanguageSource>>,
    /// Fork (slice 5): what the manual `/dream` needs: the directory of the model-io files and the table of its reminders. With
    /// `memory_files` it makes the session actors answer `/dream`; None answers it as disabled.
    pub dream: Option<DreamExtension>,
    /// Fork: the platform's model catalog, which a desktop subagent's own selection is checked against before it
    /// starts (specs/fork-rust-subagent-runtime-config.md rule 9). Only the desktop app-server gives it.
    pub models: Option<Arc<dyn rust_cli_kernel_api::provider::ModelDirectory>>,
    /// Fork: command hooks get Node's stdin and a transcript file (specs/fork-rust-agent-parity.md "Command hook
    /// stdin"). Only the app-server gives it.
    pub hook_transcripts: Option<Arc<dyn rust_cli_kernel_api::hooks::HookTranscripts>>,
    /// Fork (rule 18): the storage root of subagent persistent memory; None when memory is off or the Host gives none.
    pub agent_memory_root: Option<std::path::PathBuf>,
    /// Fork (W7-1, specs/fork-rust-workflow-engine.md 9.2): the dynamic-workflow gate and the tools it gates. The tools
    /// reach a session only through its recorded gate, and a session without a record sees none; None registers none.
    pub dynamic_workflow: Option<DynamicWorkflowGating>,
}

/// Fork (slice 5): the dream's environment, given by the app-server.
#[derive(Clone)]
pub struct DreamExtension {
    /// Where `model-io-<session>.jsonl` files are written (`debug` or `rollout` under the CLI storage), which the dream's prompt
    /// names as the transcript root.
    pub model_io_dir: std::path::PathBuf,
    /// The reminders a finished dream leaves; the context step takes them.
    pub updates: Arc<rust_cli_kernel_api::dream::MemoryUpdates>,
}

/// Fork (W7-1): the per-session gate source and the dynamic-workflow tools it gates (`runtime::workflow_gate`).
#[derive(Clone)]
pub struct DynamicWorkflowGating {
    pub gates: Arc<dyn rust_cli_kernel_api::dynamic_workflow::DynamicWorkflowGates>,
    pub tools: Vec<Arc<dyn rust_cli_kernel_api::tool::Tool>>,
}

impl Extensions {
    /// 没有 MCP、没有插件；skill 照常从执行环境发现。
    pub fn none() -> Self {
        Self {
            config: ExtConfig::default(),
            cron_store: None,
            peers: rust_cli_session::PeerDeps::off(),
            streaming_input: false,
            monitor: false,
            node_desktop: false,
            automation: None,
            off_peak: None,
            topic_resources: None,
            app_tools: None,
            acp: None,
            code_intelligence: None,
            subagent_config: None,
            tool_search_modes: None,
            project_memory: None,
            memory_files: None,
            memory_roots: None,
            memory_overrides_home: None,
            prompt_overrides: None,
            reply_language: None,
            dream: None,
            models: None,
            hook_transcripts: None,
            agent_memory_root: None,
            dynamic_workflow: None,
        }
    }
}

/// 插件里的 agent 文件与 hooks（ext.md §4）；hooks 里的坏项跳过并记警告（hooks.md D1）。
/// Fork (specs/fork-rust-workspace-plugins-mcp.md): the agent files alone, for the workspace
/// lookups that must not re-parse the plugin hooks on every call.
pub(crate) fn plugin_agent_files(plugins: &Plugins) -> Vec<PluginAgentFile> {
    plugins
        .0
        .iter()
        .flat_map(|plugin| {
            plugin.agent_files.iter().map(|file| PluginAgentFile {
                id: plugin.id.clone(),
                plugin: plugin.name.clone(),
                root: plugin.dir.clone(),
                path: file.path.clone(),
                namespace: file.namespace.clone(),
            })
        })
        .collect()
}

pub(crate) fn plugin_parts(plugins: &Plugins) -> (Vec<PluginAgentFile>, Vec<PluginHooks>) {
    let agents = plugin_agent_files(plugins);
    let hooks = plugins
        .0
        .iter()
        .filter(|plugin| !plugin.hooks.is_empty())
        .map(|plugin| {
            let (hooks, warnings) =
                PluginHooks::from_json(&plugin.name, &plugin.dir, &plugin.hooks);
            for warning in warnings {
                tracing::warn!(warning, "plugin hooks");
            }
            hooks
        })
        .collect();
    (agents, hooks)
}

#[cfg(test)]
#[path = "ext_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ext_lsp_tests.rs"]
mod lsp_tests;
