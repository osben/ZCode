//! 扩展：skill、MCP、插件（docs/specs/rust-cli/ext.md）。
//!
//! - skill（[`skills`]）：来源与优先级、SKILL.md frontmatter、清单与预算、Skill 工具（参数替换、变量、
//!   `!` 内联命令）、`paths` 条件激活；
//! - MCP（[`mcp`]）：连接管理（握手、工具清单、调用、通知、重连）、工具命名与包装、结果转换与截断、
//!   instructions、resources；传输经 kernel-api 的 [`McpTransport`]，本地实现在 env-local；
//! - 插件（[`plugins`]）：来源与启用判定、目录与 manifest，提供 skill、MCP 服务器、agent 与 hooks。
//!
//! 不做 IO：文件经执行环境端口，MCP 消息经传输端口，任务经 base 的 [`Spawner`]。runtime 组装：
//! [`Ext::registry`] 包住基础工具注册表（加上 Skill 与 MCP 工具），[`Ext::listings`] 是 skill 清单与
//! MCP instructions 的来源，[`Ext::start`] 在内核建好后开始连接 MCP 服务器。

#[cfg(test)]
mod clock_tests;
mod incognito;
pub mod mcp;
pub mod plugins;
pub mod skills;
#[cfg(test)]
mod test_support;
pub mod workspace_layer;

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_base::Spawner;
use rust_cli_kernel_api::clock::{Clock, Ids};
use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::listing::{ListingEntry, ListingSource, Listings};
use rust_cli_kernel_api::machine::{EnvInfo, Files};
use rust_cli_kernel_api::mcp::McpTransport;
use rust_cli_kernel_api::mcp_state::McpConnections;
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::orchestration::{
    ContextRequest, OrchestrationError, ScopedGate, ToolRegistry, ToolSnapshot,
};
use rust_cli_kernel_api::tool::Tool;
use rust_cli_kernel_api::tool_names::WAIT_FOR_MCP_SERVERS;

pub use incognito::IncognitoTools;
pub use mcp::{McpManager, McpScope, McpServer, McpServers, McpSettings};
pub use plugins::{Plugin, PluginAgentFile, PluginSources, Plugins};
use rust_cli_kernel_api::incognito::{IncognitoKey, IncognitoProfiles, IncognitoToolGate};
use rust_cli_kernel_api::tool_names;
pub use skills::{Skill, SkillCatalog, SkillCommands, SkillSource, SkillTool};
pub use workspace_layer::{
    PluginHooksSink, WorkspaceConfig, WorkspaceConfigLoader, WorkspaceLayer,
};

/// ext 用到的端口，由 runtime 注入。
#[derive(Clone)]
pub struct ExtPorts {
    /// skill、插件都是本机的文件（工作区、用户目录、插件缓存），经本机的端口读（runtime 从注册表的本机取，
    /// remote-exec.md §3、§15.8.1）。
    pub info: Arc<dyn EnvInfo>,
    pub files: Arc<dyn Files>,
    pub ids: Arc<dyn Ids>,
    /// Skill 的 `!` 命令用判决链（带 skill 的 `allowed-tools`，ext.md §2.5）。
    pub gate: Arc<dyn ScopedGate>,
    pub mcp: Arc<dyn McpTransport>,
    /// 远端机器的注册表（R5，remote-exec.md §22.6）：绑定到远端机器的 MCP 服务器从这里取那台机器的管道；None 时
    /// （只给测试的组装）它们都连不上。
    pub machines: Option<Arc<dyn rust_cli_kernel_api::env_registry::EnvironmentRegistry>>,
    /// MCP 的连接任务在这里启动。
    pub spawner: Spawner,
    /// MCP 等待的截止时刻（ext.md §3.3.1、§3.8）。
    pub clock: Arc<dyn Clock>,
    /// Fork: the sessions' incognito profiles (the runtime's one owner).
    pub incognito: IncognitoProfiles,
    /// Fork: the sessions' workspaces (specs/fork-rust-workspace-plugins-mcp.md): the per-workspace
    /// MCP views resolve a session's group through it.
    pub sessions: rust_cli_kernel_api::workspace_key::SessionWorkspaces,
    /// Fork F3b(b): the Node helper's app-provided tools (specs/fork-rust-node-helper.md); None without a helper.
    pub app_tools: Option<Arc<dyn rust_cli_kernel_api::app_tool::AppToolHost>>,
}

/// 入口层给出的配置快照。
#[derive(Debug, Clone, Default)]
pub struct ExtConfig {
    /// MCP 服务器、连接与调用的超时、输出上限（ext.md §3.1）。
    pub mcp: McpSettings,
    /// 插件目录（`--plugin-dir`，执行环境里的路径，ext.md §4）。
    pub plugin_dirs: Vec<EnvPath>,
    /// Node 配置与已安装插件给出的候选目录与启用设置（ext.md §4.1、config.md §2.1）。
    pub plugins: PluginSources,
    /// MCP 服务器与插件所在的工作区（stdio 服务器的 cwd）；None 时不连接 MCP、不加载插件。
    pub workspace: Option<WorkspaceRef>,
    /// 配置里停用的 MCP 服务器（`enabled: false`）：登记为 disabled、不连接，`/mcp enable` 时才连
    /// （docs/specs/rust-cli/tui-manage.md §6.1）。
    pub mcp_disabled: Vec<McpServer>,
    /// Fork: the desktop Host owns schedules (specs/fork-rust-automations.md, slice 2). The builtin `/loop` skill,
    /// which schedules through this process's own cron, is not offered, like Node's desktop agent. The runtime sets it
    /// from `Extensions::automation`; a value set elsewhere is overwritten.
    pub host_automations: bool,
    /// Fork (specs/fork-rust-helper-plugins-live.md): the process root's plugin set is re-read at each session open
    /// like any workspace's (the desktop app-server). The TUI and `-p` leave it to the process group.
    pub process_reread: bool,
    /// Fork (specs/fork-rust-desktop-lazy-mcp.md): the process set's MCP servers connect on a session's first turn or
    /// an MCP status listing, not at `Ext::start` (the desktop app-server). The TUI and `-p` connect at start.
    pub lazy_process_mcp: bool,
}

pub struct Ext {
    skills: Arc<SkillCatalog>,
    commands: Arc<SkillCommands>,
    mcp: Arc<McpManager>,
    layer: Arc<WorkspaceLayer>,
    registry: Arc<ExtRegistry>,
    incognito: IncognitoTools,
    /// 插件目录（`--plugin-dir` 与入口给的候选，都在本机）。
    files: Arc<dyn Files>,
    config: ExtConfig,
}

impl Ext {
    /// `base` 是基础工具注册表（文件、Bash 等）；Skill 的 `!` 命令用其中的 `Bash`。
    pub fn new(ports: ExtPorts, base: Arc<dyn ToolRegistry>, config: ExtConfig) -> Self {
        let skills = Arc::new(
            SkillCatalog::new(ports.info.clone(), ports.files.clone())
                .with_loop(!config.host_automations),
        );
        // Fork (W9b-3, 9.58): the Node bundle entry the Host gave this agent locates the bundled skill pack.
        skills.set_bundled_entry_dir(skills::helper_entry_dir(
            config
                .plugins
                .env
                .get(rust_cli_base::names::env::ZCODE_FORK_NODE_HELPER_COMMAND),
        ));
        let runner = base
            .find(tool_names::BASH)
            .map(|bash| skills::runner(bash, ports.gate.clone(), ports.ids.clone()));
        // 用户调用（`/<名字>`，ext.md §2.7）与 Skill 工具共用目录与 `!` 命令的执行者。
        let commands = Arc::new(SkillCommands::new(skills.clone(), runner.clone()));
        let skill_tool: Arc<dyn Tool> =
            Arc::new(SkillTool::new(skills.clone(), ports.ids.clone(), runner));
        let mcp = Arc::new(McpManager::new(
            ports.mcp.clone(),
            ports.spawner.clone(),
            config.mcp.clone(),
            ports.clock.clone(),
        ));
        if let Some(machines) = ports.machines.clone() {
            mcp.set_machines(machines);
        }
        // Fork: one MCP group per workspace of the shared task runtime; the process group is the
        // manager above (specs/fork-rust-workspace-plugins-mcp.md). The registry resolves a
        // session's group through it.
        let workspace_mcp = Arc::new(crate::mcp::workspaces::WorkspaceMcp::new(
            ports.mcp.clone(),
            ports.spawner.clone(),
            config.mcp.clone(),
            ports.clock.clone(),
            ports.machines.clone(),
            mcp.clone(),
        ));
        // Only the user-scope servers belong in every workspace's group; the process's own project
        // servers (a process started inside a project) stay in the process group alone
        // (specs/fork-rust-workspace-plugins-mcp.md).
        let user_servers = config
            .mcp
            .servers
            .iter()
            .filter(|server| server.scope != crate::mcp::McpScope::Project)
            .cloned()
            .collect();
        let layer = Arc::new(WorkspaceLayer::new(
            ports.files.clone(),
            workspace_mcp.clone(),
            config.plugin_dirs.clone(),
            user_servers,
            config.workspace.clone(),
        ));
        // Fork: the skill catalog reads a loaded workspace's own plugin roots.
        skills.set_workspace_layer(layer.clone());
        if config.lazy_process_mcp {
            mcp.set_lazy_start();
        }
        if config.process_reread {
            layer.enable_process_reread();
        }
        skills.set_incognito(ports.incognito.clone());
        let incognito = IncognitoTools::new(
            ports.incognito,
            workspace_mcp.clone(),
            ports.sessions.clone(),
        );
        let registry = Arc::new(ExtRegistry {
            base,
            skill: skill_tool,
            wait: Arc::new(mcp::WaitForMcpServers::new(Arc::downgrade(&mcp))),
            mcp: mcp.clone(),
            workspace_mcp,
            sessions: ports.sessions.clone(),
            incognito: incognito.clone(),
            app_tools: ports.app_tools.clone(),
        });
        Self {
            skills,
            commands,
            mcp,
            layer,
            registry,
            incognito,
            files: ports.files,
            config,
        }
    }

    /// Fork: the per-workspace plugin/MCP layer (specs/fork-rust-workspace-plugins-mcp.md); the
    /// runtime wires the cli loader and hands the layer to the kernel's session opens.
    pub fn workspace_layer(&self) -> &Arc<WorkspaceLayer> {
        &self.layer
    }

    /// Fork (F7 PR 1): the MCP App port of the sessions' Rust-run servers.
    pub fn mcp_app_host(&self) -> Arc<dyn rust_cli_kernel_api::mcp_app::McpAppHost> {
        self.registry.clone()
    }

    /// Fork (`process/childProcesses`): where the servers the connection table lists came from.
    pub fn mcp_provenance(&self) -> Arc<dyn rust_cli_kernel_api::mcp::McpProvenance> {
        self.registry.clone()
    }

    /// Fork: the MCP group a session reads (its workspace's, else the process one).
    pub fn mcp_for_session(
        &self,
        session: &rust_cli_kernel_api::ids::SessionId,
    ) -> Arc<McpManager> {
        self.registry.session_mcp(session)
    }

    /// Fork: the plugin set a session's helper admission resolves (specs/fork-rust-node-helper.md
    /// F3, per-workspace admission): its workspace's loaded layer's set, when one is loaded for the
    /// recorded workspace; `None` keeps the process catalog (the TUI and `-p`, a session whose
    /// workspace has no loaded layer).
    pub fn plugins_for_session(
        &self,
        session: &rust_cli_kernel_api::ids::SessionId,
    ) -> Option<Arc<Plugins>> {
        self.layer
            .plugins_of_session(&self.registry.sessions, session)
    }

    /// 主线程的工具注册表：基础工具、Skill、MCP 工具（ext.md §1）。
    /// 单次的 `-p`：内置 `/loop` 的 Monitor 超时随它（tools-more.md §17.1）。
    pub fn set_print_session(&self, print: bool) {
        self.skills.set_print_session(print);
        self.mcp.set_print_session(print);
        self.layer.set_print_session(print);
    }

    pub fn registry(&self) -> Arc<dyn ToolRegistry> {
        self.registry.clone()
    }

    /// skill 清单与 MCP instructions 的来源。
    pub fn listings(&self) -> Arc<dyn ListingSource> {
        Arc::new(ExtListings {
            skills: self.skills.clone(),
            mcp: self.mcp.clone(),
            incognito: self.incognito.clone(),
        })
    }

    /// Fork: the incognito tool gate (the executor's call-time check and ToolSearch read it).
    pub fn incognito_tools(&self) -> Arc<dyn IncognitoToolGate> {
        Arc::new(self.incognito.clone())
    }

    pub fn skills(&self) -> &Arc<SkillCatalog> {
        &self.skills
    }

    /// 用户调用 skill 的展开与斜杠补全（ext.md §2.7）。
    pub fn user_commands(&self) -> Arc<dyn rust_cli_kernel_api::user_command::UserCommands> {
        self.commands.clone()
    }

    pub fn mcp(&self) -> &Arc<McpManager> {
        &self.mcp
    }

    /// 加载插件、开始连接 MCP 服务器（每个服务器一个连接任务，不等待）。返回加载好的插件：其中的
    /// agent 文件与 hooks 由 runtime 交给 agents 与 hooks（ext.md §4）。
    pub async fn start(&self) -> Plugins {
        let Some(workspace) = self.config.workspace.clone() else {
            return Plugins::default();
        };
        let loaded = plugins::load_all(
            self.files.as_ref(),
            &workspace,
            &self.config.plugin_dirs,
            &self.config.plugins,
        )
        .await
        .plugins;
        self.skills.set_plugin_roots(loaded.skill_roots());
        self.layer.note_process_plugins(&loaded);
        let mut servers = self.config.mcp.servers.clone();
        servers.extend(loaded.mcp_servers());
        self.mcp.note_plugin_ids(loaded.mcp_plugin_ids());
        self.mcp.start(workspace, servers);
        self.mcp.register_disabled(self.config.mcp_disabled.clone());
        loaded
    }

    /// `-p` 在第一个请求前的等待（ext.md §3.3.1）：alwaysLoad 的服务器与第一条命令前的 prewait，到期就开跑。
    pub async fn wait_for_print(&self) {
        self.layer.wait_for_print().await;
    }
}

/// 基础工具在前，Skill 其次（有连接中的服务器时再加 WaitForMcpServers），MCP 工具最后（MCP 工具是连接任务发布的
/// 快照）。发给模型前按名字排序（tools-more.md §3.3）。
struct ExtRegistry {
    base: Arc<dyn ToolRegistry>,
    skill: Arc<dyn Tool>,
    /// WaitForMcpServers（ext.md §3.8）：有 Pending 的服务器、或这个会话带过它（declared）时在工具表里。启用 ToolSearch
    /// 时由主循环去掉（tools-more.md §3.3 第 4 条）。
    wait: Arc<dyn Tool>,
    mcp: Arc<McpManager>,
    workspace_mcp: Arc<crate::mcp::workspaces::WorkspaceMcp>,
    sessions: rust_cli_kernel_api::workspace_key::SessionWorkspaces,
    incognito: IncognitoTools,
    /// Fork F3b(b): the session's app-provided tools come from this host's overlay (after the MCP tools).
    app_tools: Option<Arc<dyn rust_cli_kernel_api::app_tool::AppToolHost>>,
}

impl ExtRegistry {
    /// Fork: the MCP group a session reads (specs/fork-rust-workspace-plugins-mcp.md): its
    /// workspace's group when a loaded layer started one, else the process group (the TUI, `-p`,
    /// a session without a workspace, or a fail-closed Invalid slot).
    fn session_mcp(&self, session: &SessionId) -> Arc<McpManager> {
        self.workspace_mcp.for_session(&self.sessions, session)
    }

    /// Fork: the wait tool bound to `manager` — the session's group when one is resolved, so its
    /// pending servers are the ones waited on.
    fn wait_of(&self, manager: &Arc<McpManager>) -> Arc<dyn Tool> {
        if Arc::ptr_eq(manager, &self.mcp) {
            self.wait.clone()
        } else {
            Arc::new(mcp::WaitForMcpServers::new(Arc::downgrade(manager)))
        }
    }

    /// Fork F3b(b): the one app-provided tool of `session` named `name`, built alone (a lookup does not wrap the set).
    fn app_tool_of(
        &self,
        session: &SessionId,
        mcp: &McpManager,
        name: &str,
    ) -> Option<Arc<dyn Tool>> {
        let host = self.app_tools.as_ref()?;
        mcp::app_provided_tool(host, session, name, mcp.settings().max_output_tokens)
    }

    /// Fork F3b(b): the session's app-provided tools (empty without a helper), after `tools`. The configured MCP output
    /// budget of the session's group bounds them, as it bounds its MCP tools.
    fn app_tools_of(&self, session: &SessionId) -> Vec<Arc<dyn Tool>> {
        match &self.app_tools {
            Some(host) => {
                let max_output_tokens = self.session_mcp(session).settings().max_output_tokens;
                mcp::app_provided_tools(host, session, max_output_tokens)
            }
            None => Vec::new(),
        }
    }

    /// Node's `replaceMcpAppProvidedTools` keeps the existing tool on a name collision: an app tool whose name a listed
    /// tool already has is not listed.
    fn with_app_tools(
        &self,
        session: &SessionId,
        mut tools: Vec<Arc<dyn Tool>>,
    ) -> Vec<Arc<dyn Tool>> {
        // A name is taken when lookup resolves it to a listed tool (`answers_to`: its own name or a legacy one), and each
        // accepted app tool takes its name for the rest, so a host that lists one name twice shows it once.
        for app in self.app_tools_of(session) {
            if !tools
                .iter()
                .any(|tool| rust_cli_kernel_api::tool::answers_to(tool.as_ref(), app.name()))
            {
                tools.push(app);
            }
        }
        tools
    }

    /// `base` is the built-in layer's list: the session-less one for `tools()`, the session's own for a snapshot, so a
    /// session-gated tool (the dynamic-workflow tools, W7-1) reaches the model's list.
    fn assemble_with(
        &self,
        base: Vec<Arc<dyn Tool>>,
        wait_tool: Arc<dyn Tool>,
        wait: bool,
        mcp: Vec<Arc<dyn Tool>>,
    ) -> Vec<Arc<dyn Tool>> {
        let mut tools = base;
        tools.push(self.skill.clone());
        if wait {
            tools.push(wait_tool);
        }
        tools.extend(mcp);
        tools
    }
}

impl ToolRegistry for ExtRegistry {
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.assemble_with(
            self.base.tools(),
            self.wait.clone(),
            self.mcp.has_pending(),
            self.mcp.tools(),
        )
    }

    fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if name == self.skill.name() {
            return Some(self.skill.clone());
        }
        // 快照里带过它、之后服务器连上了，这次调用照常执行（按请求时的工具表找）：有服务器就找得到。
        if name == WAIT_FOR_MCP_SERVERS && self.mcp.has_servers() {
            return Some(self.wait.clone());
        }
        self.base.find(name).or_else(|| self.mcp.find(name))
    }

    /// Fork: an incognito session looks MCP tools up among the servers its profile keeps, the same servers as its
    /// snapshot (`snapshot_where`), so a hidden plugin server whose tool name collides never answers.
    fn find_for(&self, session: &SessionId, name: &str) -> Option<Arc<dyn Tool>> {
        // Fork: MCP tools resolve through the session's workspace group on both paths, so a
        // project-only tool answers and a same-named user tool does not run against the process
        // group's connection (specs/fork-rust-workspace-plugins-mcp.md). The group resolves only
        // after the cheap hits miss (the skill and the base registry take no locks).
        if name == self.skill.name() {
            return Some(self.skill.clone());
        }
        if name == WAIT_FOR_MCP_SERVERS {
            let mcp = self.session_mcp(session);
            return mcp.has_servers().then(|| self.wait_of(&mcp));
        }
        let base = self.base.find_for(session, name);
        if base.is_some() {
            return base;
        }
        let mcp = self.session_mcp(session);
        let mcp_hit = match self.incognito.profile(session) {
            None => mcp.find(name),
            Some(profile) => mcp
                .snapshot_where(|scope| incognito::keeps_scope(&profile, scope))
                .0
                .into_iter()
                .find(|tool| rust_cli_kernel_api::tool::answers_to(tool.as_ref(), name)),
        };
        // Fork F3b(b): an app-provided tool of this session (its helper's set, never another session's) answers only
        // where no MCP tool of the session does, as Node keeps the existing tool on a collision.
        mcp_hit.or_else(|| self.app_tool_of(session, &mcp, name))
    }

    fn withheld(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.base.withheld(name)
    }

    /// 内置注册表的规则（工作线 F134：以前是缺省的 false，内置注册表也是 false）。
    fn hides(&self, name: &str) -> bool {
        self.base.hides(name)
    }

    /// 内置工具在前、skill 与 MCP 工具接在后面，发请求前照内置注册表的规则排（同上）。
    fn keeps_order(&self) -> bool {
        self.base.keeps_order()
    }

    /// MCP 工具、连接中的服务器与 instructions 在同一把锁里取（query.md §1.3，修复线 F36）。
    fn snapshot(&self, session: &SessionId) -> ToolSnapshot {
        // Fork: the session reads its workspace's MCP group, not the process's
        // (specs/fork-rust-workspace-plugins-mcp.md).
        let mcp = self.session_mcp(session);
        let wait_tool = self.wait_of(&mcp);
        // Fork (W7-1): the built-in layer's session view, so a session-gated tool reaches the model's list.
        let base = self.base.snapshot(session).tools;
        if let Some(profile) = self.incognito.profile(session) {
            // Fork: an incognito session sees only the servers and tools its profile keeps.
            let (tools, view) = mcp.snapshot_where(|scope| incognito::keeps_scope(&profile, scope));
            let wait =
                !view.pending().is_empty() || (mcp.declared(session) && !view.servers.is_empty());
            let mut tools = self.assemble_with(base, wait_tool, wait, tools);
            tools.retain(|tool| !self.incognito.hides(session, tool.as_ref()));
            return ToolSnapshot {
                tools: self.with_app_tools(session, tools),
                mcp: Some(view),
            };
        }
        let (tools, view) = mcp.snapshot();
        let wait = !view.pending().is_empty() || mcp.declared(session);
        ToolSnapshot {
            tools: self.with_app_tools(session, self.assemble_with(base, wait_tool, wait, tools)),
            mcp: Some(view),
        }
    }

    fn mcp(&self) -> Option<Arc<dyn McpConnections>> {
        Some(self.mcp.clone())
    }

    fn mcp_for(&self, session: &SessionId) -> Option<Arc<dyn McpConnections>> {
        Some(self.session_mcp(session))
    }
}

impl rust_cli_kernel_api::mcp::McpProvenance for ExtRegistry {
    fn official_plugin_server(&self, server: &str) -> bool {
        self.workspace_mcp.official_plugin_server(server)
    }
}

/// Fork (F7 PR 1): the session's MCP group answers the panel port, so a panel reads the same connection the model uses.
#[async_trait]
impl rust_cli_kernel_api::mcp_app::McpAppHost for ExtRegistry {
    fn owner(
        &self,
        session: &SessionId,
        server: &str,
    ) -> Option<rust_cli_kernel_api::mcp_app::McpAppOwner> {
        use rust_cli_kernel_api::mcp_app::McpAppOwner;
        let helper = self.session_mcp(session).is_helper_transport(server)?;
        Some(if helper {
            McpAppOwner::Helper
        } else {
            McpAppOwner::Rust
        })
    }

    fn connection(
        &self,
        session: &SessionId,
        server: &str,
    ) -> Option<rust_cli_kernel_api::mcp_app::McpAppConnection> {
        self.session_mcp(session).app_connection(server)
    }

    async fn wait_connection(
        &self,
        session: &SessionId,
        server: &str,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Option<rust_cli_kernel_api::mcp_app::McpAppConnection> {
        let manager = self.session_mcp(session);
        manager.wait_server_settled(server, cancel).await;
        manager.app_connection(server)
    }

    fn on_connection_changed(
        &self,
        session: &SessionId,
        server: &str,
        callback: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<rust_cli_kernel_api::mcp_app::McpAppSubscription> {
        self.session_mcp(session)
            .on_app_connection_changed(server, callback)
            .map(|subscription| Box::new(subscription) as _)
    }

    fn tool_visibility(
        &self,
        session: &SessionId,
        server: &str,
        tool: &str,
    ) -> Option<Vec<String>> {
        self.session_mcp(session).tool_visibility(server, tool)
    }

    async fn request(
        &self,
        session: &SessionId,
        server: &str,
        expected: &rust_cli_kernel_api::mcp_app::McpAppConnection,
        method: &str,
        params: serde_json::Value,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<serde_json::Value, rust_cli_kernel_api::mcp_app::McpAppError> {
        self.session_mcp(session)
            .app_request(server, expected, method, params, cancel)
            .await
    }

    async fn subscribe(
        &self,
        session: &SessionId,
        server: &str,
        expected: &rust_cli_kernel_api::mcp_app::McpAppConnection,
        uri: &str,
        subscriber: &str,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), rust_cli_kernel_api::mcp_app::McpAppError> {
        self.session_mcp(session)
            .app_subscribe(server, expected, uri, subscriber, cancel)
            .await
    }

    async fn unsubscribe(&self, session: &SessionId, server: &str, uri: &str, subscriber: &str) {
        self.session_mcp(session)
            .app_unsubscribe(server, uri, subscriber)
            .await;
    }

    fn unsubscribe_prefix(&self, session: &SessionId, prefix: &str) -> usize {
        self.session_mcp(session).app_unsubscribe_prefix(prefix)
    }

    fn on_resource_notice(
        &self,
        session: &SessionId,
        server: &str,
        callback: rust_cli_kernel_api::mcp_app::McpResourceCallback,
    ) -> Option<rust_cli_kernel_api::mcp_app::McpAppSubscription> {
        self.session_mcp(session)
            .on_app_resource_notice(server, callback)
            .map(|subscription| Box::new(subscription) as _)
    }
}

struct ExtListings {
    skills: Arc<SkillCatalog>,
    mcp: Arc<McpManager>,
    incognito: IncognitoTools,
}

#[async_trait]
impl ListingSource for ExtListings {
    async fn listings(&self, request: &ContextRequest) -> Result<Listings, OrchestrationError> {
        self.listings_for(request, &[]).await
    }

    async fn listings_for(
        &self,
        request: &ContextRequest,
        history: &[Message],
    ) -> Result<Listings, OrchestrationError> {
        // Fork: without skills the listing is empty; the Skill tool stays (Node drops only the listing).
        if self
            .incognito
            .profiles()
            .excludes(&request.session, IncognitoKey::Skills)
        {
            return Ok(Listings::default());
        }
        let skills = self
            .skills
            .listing(
                &request.workspace,
                Some(&request.session),
                history,
                &request.selection.model,
            )
            .await;
        Ok(Listings {
            skills,
            ..Listings::default()
        })
    }

    /// 调用过的 skill（compact.md §3.4）。
    async fn invoked_skills(
        &self,
        request: &ContextRequest,
        history: &[Message],
    ) -> Result<Vec<rust_cli_kernel_api::listing::InvokedSkill>, OrchestrationError> {
        Ok(self.skills.invoked(&request.workspace, history).await)
    }

    /// 输入中间的 skill 提及（ext.md §2.8）。
    async fn skill_mentions(
        &self,
        request: &ContextRequest,
        input: &str,
    ) -> Result<Vec<String>, OrchestrationError> {
        Ok(self
            .skills
            .mentions(&request.workspace, Some(&request.session), input)
            .await)
    }

    /// 有工具快照时用快照里的（与工具同一时点，query.md §1.3）；否则取现在的。
    async fn mcp_instructions(
        &self,
        request: &ContextRequest,
    ) -> Result<Vec<ListingEntry>, OrchestrationError> {
        Ok(
            match (&request.mcp, self.incognito.profile(&request.session)) {
                (Some(view), _) => view.instructions.clone(),
                (None, None) => self.mcp.instructions(),
                (None, Some(profile)) => {
                    self.mcp
                        .snapshot_where(|scope| incognito::keeps_scope(&profile, scope))
                        .1
                        .instructions
                }
            },
        )
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
