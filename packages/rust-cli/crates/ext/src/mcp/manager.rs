//! MCP 连接管理（docs/specs/rust-cli/ext.md §3.3）：每个服务器一个连接任务，状态与工具快照只在这里，
//! 注册表每步读当前快照；`list_changed` 重新拉取；HTTP / SSE 断开后退避重连。

use rust_cli_base::sync::LockUnpoisoned;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use rust_cli_base::Spawner;
use rust_cli_kernel_api::clock::Clock;
use rust_cli_kernel_api::env::WorkspaceRef;
use rust_cli_kernel_api::env_registry::EnvironmentRegistry;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::listing::ListingEntry;
use rust_cli_kernel_api::manage::{McpServerInfo, McpServerState};
use rust_cli_kernel_api::mcp::{McpTransport, McpTransportConfig};
use rust_cli_kernel_api::tool::Tool;
use serde_json::Value;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

// Fork (specs/fork-rust-node-helper.md, F7 PR 1): the MCP App view of a connection (identity, generation, listeners).
pub(super) mod app_connection;
/// Fork (F7 PR 4): the resource subscriptions of a server's connection.
pub(super) mod app_resources;
use super::config::{McpServer, McpServerOptions, McpSettings};
use super::connection::{self, Session, has_capability};
use super::notices::{PROMPTS_LIST_KIND, TOOLS_LIST_KIND};
use super::oauth_hooks::ChallengeRefresh;
use super::resources;
use super::retired::is_retired_cua_server;
use super::rpc::{Client, Notice};
use super::tool::{McpTool, name_too_long, note_long_names};

/// 断开后重连的次数与退避。
const MAX_RECONNECTS: u32 = 5;
const INITIAL_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;

/// 一个服务器的连接状态（ext.md §3.3）。附带的标记只在它所属的变体里，非法组合（例如停用的服务器“在重连”）写不出来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpStatus {
    /// 连接中。
    Pending {
        /// 连上过、断开后在退避重连（HTTP / SSE）；直接调用时不等它（ext.md §3.8）。
        reconnecting: bool,
        /// 这次断开是 HTTP 会话过期（工具调用据此等重连、重试一次）。
        expired: bool,
    },
    /// 已连接。
    Connected {
        /// `-p` 里连上过的 stdio 服务器断开了，工具留着、等下次调用再连（ext.md §3.3.3）。
        dormant: bool,
    },
    Failed {
        reason: String,
    },
    /// 停用（配置里 `enabled: false`，或 `/mcp disable`，docs/specs/rust-cli/tui-manage.md §6）：不连接。
    Disabled,
}

impl McpStatus {
    /// 首次连接（或 `/mcp reconnect`、启用）的连接中。
    pub const CONNECTING: Self = Self::Pending {
        reconnecting: false,
        expired: false,
    };
    /// 已连接、客户端可用。
    pub const CONNECTED: Self = Self::Connected { dormant: false };

    /// 界面与等待用的状态（不带附带的标记）。
    pub fn state(&self) -> McpServerState {
        match self {
            Self::Pending { .. } => McpServerState::Pending,
            Self::Connected { .. } => McpServerState::Connected,
            Self::Failed { .. } => McpServerState::Failed,
            Self::Disabled => McpServerState::Disabled,
        }
    }

    fn connected(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }

    fn pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }
}

struct Server {
    config: McpServer,
    status: McpStatus,
    client: Option<Arc<Client>>,
    tools: Vec<Arc<dyn Tool>>,
    instructions: Option<String>,
    resources: bool,
    prompts: Vec<Value>,
    /// 叫醒等下次调用的连接任务。
    wake: Arc<Notify>,
    /// 连接任务的代号：重连、停用时加一；旧任务的状态更新因代号不符被丢弃（tui-manage.md §6.1）。
    generation: u64,
    /// 停掉当前连接任务的取消消息。
    cancel: CancellationToken,
    /// Fork (F3 "Lazy start"): a helper-hosted server registered at start whose connection task waits for the first
    /// tool snapshot or MCP status listing ([`Inner::wake_deferred`]).
    deferred: bool,
    /// Fork (F7 PR 1): counts the published-client changes of this server (connect, reconnect, stop). A panel lease is
    /// bound to the value it saw.
    app_generation: u64,
    /// Fork (F7 PR 1): the connection-change callbacks, by subscription id.
    app_listeners: Vec<(u64, app_connection::Listener)>,
    app_next_listener: u64,
    /// Fork (F7 PR 1): every tool of the last listing, by its MCP name, with its `_meta.ui.visibility` (empty when none).
    visibility: BTreeMap<String, Vec<String>>,
    /// Fork (F7 PR 4): the resource subscriptions made on the current connection (a new published client clears them).
    resource_subs: app_resources::ResourceSubscriptions,
    /// Fork (F7 PR 4): the current connection declares `resources.subscribe`.
    resources_subscribe: bool,
    /// Fork (F7 PR 4): the resource notification callbacks, by subscription id.
    resource_listeners: Vec<(u64, app_resources::ResourceListener)>,
    resource_next_listener: u64,
}

impl Server {
    fn new(config: McpServer, status: McpStatus) -> Self {
        Self {
            config,
            status,
            client: None,
            tools: Vec::new(),
            instructions: None,
            resources: false,
            prompts: Vec::new(),
            wake: Arc::new(Notify::new()),
            generation: 0,
            cancel: CancellationToken::new(),
            deferred: false,
            app_generation: 0,
            app_listeners: Vec::new(),
            app_next_listener: 0,
            visibility: BTreeMap::new(),
            resource_subs: app_resources::ResourceSubscriptions::default(),
            resources_subscribe: false,
            resource_listeners: Vec::new(),
            resource_next_listener: 0,
        }
    }
}

pub(crate) struct Inner {
    transport: Arc<dyn McpTransport>,
    /// 远端机器的注册表（R5）：绑定到远端的服务器从这里取那台机器的 `mcp()`（remote-exec.md §22.6）。
    machines: OnceLock<Arc<dyn EnvironmentRegistry>>,
    /// PR2 (`oauth_hooks.rs`): the OAuth coordinator, set once by `enable_oauth`.
    pub(super) oauth: OnceLock<Arc<super::oauth::McpOAuthCoordinator>>,
    spawner: Spawner,
    settings: McpSettings,
    servers: Mutex<BTreeMap<String, Server>>,
    /// 每次状态变化加一；等待方据此醒来重新检查。
    changed: watch::Sender<u64>,
    /// `start` 给的工作区（重连与启用时用）。
    workspace: Mutex<Option<WorkspaceRef>>,
    /// 等待的截止时刻用注入的时钟算（ext.md §3.3.1、§3.8）。
    clock: Arc<dyn Clock>,
    /// 主线程的请求带过 WaitForMcpServers 的会话（declared，ext.md §3.8）；会话关闭时去掉。
    declared: Mutex<HashSet<SessionId>>,
    /// 名字太长、记过日志的工具（每个名字只记一次，ext.md §3.4）。
    noted_names: Mutex<HashSet<String>>,
    /// print 会话（`-p`、stream-json）：连上过的 stdio 服务器断开时等下次调用再连（ext.md §3.3.3）。
    print: AtomicBool,
    /// 有 resources 能力的服务器连上过：之后三个资源工具一直在（ext.md §3.3.3）。
    resources_seen: AtomicBool,
    /// Fork (F3 "Lazy start"): some server waits in [`Server::deferred`].
    deferred: AtomicBool,
    /// Fork (specs/fork-rust-plugin-ui-tool-result.md): the owning plugin's id of each plugin-declared server, for the
    /// `ui.pluginId` of a tool result's display. Only grows: a server name is `plugin:<plugin>:<server>`.
    plugin_ids: Mutex<BTreeMap<String, String>>,
    /// Fork (`specs/fork-rust-mcp-isolation.md`): the table of shared connections and the workspace key of the session
    /// this manager serves. Set once on a session manager; the process manager opens every connection itself.
    shared: OnceLock<(Arc<super::shared::SharedConnections>, String)>,
    /// Fork: a template group records its servers and connects none (its sessions fork their own managers).
    passive: AtomicBool,
    /// Fork (specs/fork-rust-desktop-lazy-mcp.md): every server `start` registers waits in [`Server::deferred`]
    /// (the desktop app-server's process set).
    lazy: AtomicBool,
    /// Fork: ends the background tasks that hold this manager (the machines watcher) when it shuts down.
    stop: CancellationToken,
}

impl Inner {
    /// Fork: the plugin id that declared `server` (None for a server no plugin declares).
    pub(crate) fn plugin_id_of(&self, server: &str) -> Option<String> {
        self.plugin_ids.lock_unpoisoned().get(server).cloned()
    }

    fn servers(&self) -> MutexGuard<'_, BTreeMap<String, Server>> {
        self.servers.lock_unpoisoned()
    }

    /// Fork (F3 "Lazy start"): starts the connection tasks of the deferred helper-hosted servers, once.
    pub(crate) fn wake_deferred(self: &Arc<Self>) {
        // The workspace first: a wake without one keeps the flag for the next wake.
        let Some(workspace) = self.workspace.lock_unpoisoned().clone() else {
            return;
        };
        if !self.deferred.swap(false, Ordering::AcqRel) {
            return;
        }
        let woken: Vec<_> = self
            .servers()
            .values_mut()
            .filter_map(|server| {
                std::mem::take(&mut server.deferred).then(|| {
                    (
                        server.config.clone(),
                        server.generation,
                        server.cancel.clone(),
                    )
                })
            })
            .collect();
        for (config, generation, cancel) in woken {
            let task = self
                .clone()
                .run(workspace.clone(), config, generation, cancel);
            self.spawner.spawn_resident("mcp-connection", task);
        }
    }

    /// 只改仍是这个代号的服务器：重连或停用之后，旧连接任务的更新不覆盖新的状态。
    fn update(&self, name: &str, generation: u64, change: impl FnOnce(&mut Server)) {
        // Fork (F7 PR 1): a change of the published client is a new app connection; its listeners run after the lock.
        let listeners = {
            let mut servers = self.servers();
            match servers
                .get_mut(name)
                .filter(|server| server.generation == generation)
            {
                Some(server) => {
                    // The old client is kept alive by `before` while `change` runs: its address cannot be reused by
                    // the new client, so comparing the Arcs by identity is exact.
                    let before = server.client.clone();
                    change(server);
                    if app_connection::same_client(&before, &server.client) {
                        Vec::new()
                    } else {
                        // Fork (F7 PR 4): the subscriptions were made on the old connection; a reconnect drops them.
                        server.resource_subs.clear();
                        server.app_generation = app_connection::next_generation();
                        server
                            .app_listeners
                            .iter()
                            .map(|(_, listener)| listener.clone())
                            .collect()
                    }
                }
                None => Vec::new(),
            }
        };
        for listener in listeners {
            listener();
        }
        self.changed.send_modify(|version| *version += 1);
    }

    pub(crate) fn settings(&self) -> &McpSettings {
        &self.settings
    }

    /// 这个服务器的选项（Node 配置的 `timeoutMs`、`alwaysLoad`，ext.md §3.1）；不认识的服务器用缺省值。
    pub(crate) fn options(&self, name: &str) -> McpServerOptions {
        self.servers()
            .get(name)
            .map(|server| server.config.options)
            .unwrap_or_default()
    }

    /// Fork (F3): the server is served by the Node helper.
    pub(crate) fn is_helper_hosted(&self, name: &str) -> bool {
        self.servers().get(name).is_some_and(|server| {
            server.config.transport == rust_cli_kernel_api::mcp::McpTransportConfig::NodeHelper
        })
    }

    /// 已连接的服务器的客户端。
    /// The configuration of server `name`, as the connection was started with it.
    pub(crate) fn config_of(&self, name: &str) -> Option<McpServer> {
        self.servers().get(name).map(|server| server.config.clone())
    }

    pub(crate) fn client(&self, name: &str) -> Option<Arc<Client>> {
        self.servers()
            .get(name)
            .filter(|server| server.status.connected())
            .and_then(|server| server.client.clone())
    }

    /// `-p` 里断开、等下次调用的服务器：叫醒连接任务，等它重新连上（返回新的客户端）或失败（None）。不在等
    /// 下次调用时也是 None。
    pub(crate) async fn reconnect_dormant(&self, name: &str) -> Option<Arc<Client>> {
        let wake = {
            let servers = self.servers();
            let server = servers
                .get(name)
                .filter(|server| server.status == McpStatus::Connected { dormant: true })?;
            server.wake.clone()
        };
        wake.notify_one();
        let mut changes = self.changed.subscribe();
        loop {
            match self
                .servers()
                .get(name)
                .map(|server| (&server.status, &server.client))
            {
                Some((McpStatus::Connected { dormant: false }, Some(client))) => {
                    return Some(client.clone());
                }
                Some((McpStatus::Connected { .. }, _)) => {}
                Some((
                    McpStatus::Pending { .. } | McpStatus::Failed { .. } | McpStatus::Disabled,
                    _,
                ))
                | None => return None,
            }
            if changes.changed().await.is_err() {
                return None;
            }
        }
    }

    pub(crate) fn expired(&self, name: &str) -> bool {
        self.servers()
            .get(name)
            .is_some_and(|server| matches!(server.status, McpStatus::Pending { expired: true, .. }))
    }

    /// 等服务器换上新客户端（重连成功）或不再重连。
    pub(crate) async fn wait_reconnected(&self, name: &str, old: &Arc<Client>) {
        let mut changes = self.changed.subscribe();
        loop {
            let settled = match self.servers().get(name) {
                Some(server) => match &server.status {
                    McpStatus::Connected { .. } => server
                        .client
                        .as_ref()
                        .is_some_and(|client| !Arc::ptr_eq(client, old)),
                    McpStatus::Failed { .. } | McpStatus::Disabled => true,
                    McpStatus::Pending { .. } => false,
                },
                None => true,
            };
            if settled || changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// The tools of a listing, with each tool's `_meta.ui.visibility` (Fork, F7 PR 1).
    async fn tools_of(
        self: &Arc<Self>,
        server: &str,
        client: &Client,
    ) -> (Vec<Arc<dyn Tool>>, BTreeMap<String, Vec<String>>) {
        let options = self.options(server);
        let timeout = Duration::from_millis(self.settings.connect_timeout_for(options));
        match connection::list(client, "tools/list", "tools", timeout).await {
            Ok(listed) => {
                let visibility = app_connection::visibility_of(&listed);
                let tools: Vec<Arc<dyn Tool>> = listed
                    .iter()
                    .filter_map(|item| {
                        McpTool::from_listed(
                            server,
                            item,
                            options.always_load,
                            Arc::downgrade(self),
                        )
                    })
                    .map(|tool| Arc::new(tool) as Arc<dyn Tool>)
                    .collect();
                note_long_names(server, &tools, &self.noted_names);
                (tools, visibility)
            }
            Err(error) => {
                tracing::warn!(server, %error, "MCP tools/list failed");
                (Vec::new(), BTreeMap::new())
            }
        }
    }

    async fn prompts_of(&self, server: &str, client: &Client) -> Vec<Value> {
        let timeout =
            Duration::from_millis(self.settings.connect_timeout_for(self.options(server)));
        connection::list(client, "prompts/list", "prompts", timeout)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(server, %error, "MCP prompts/list failed");
                Vec::new()
            })
    }

    /// 连上之后：拉取清单、发布，处理通知直到连接关闭；返回关闭原因与是否会话过期。
    async fn serve(
        self: &Arc<Self>,
        name: &str,
        generation: u64,
        session: Session,
    ) -> (Option<String>, bool) {
        let Session {
            client,
            mut notices,
            capabilities,
            instructions,
        } = session;
        let (tools, visibility) = if has_capability(&capabilities, "tools") {
            self.tools_of(name, &client).await
        } else {
            (Vec::new(), BTreeMap::new())
        };
        let prompts = if has_capability(&capabilities, "prompts") {
            self.prompts_of(name, &client).await
        } else {
            Vec::new()
        };
        let resources = has_capability(&capabilities, "resources");
        if resources {
            self.resources_seen.store(true, Ordering::Relaxed);
        }
        let published = client.clone();
        let subscribes = app_resources::resource_subscribes(&capabilities);
        self.update(name, generation, move |server| {
            server.status = McpStatus::CONNECTED;
            server.client = Some(published);
            server.tools = tools;
            server.visibility = visibility;
            server.prompts = prompts;
            server.instructions = instructions;
            server.resources = resources;
            server.resources_subscribe = subscribes;
        });
        tracing::info!(server = name, "MCP server connected");
        while let Some(notice) = notices.recv().await {
            match notice {
                Notice::ListChanged(kind) if kind == TOOLS_LIST_KIND => {
                    let (tools, visibility) = self.tools_of(name, &client).await;
                    self.update(name, generation, |server| {
                        server.tools = tools;
                        server.visibility = visibility;
                    });
                }
                Notice::ListChanged(kind) if kind == PROMPTS_LIST_KIND => {
                    let prompts = self.prompts_of(name, &client).await;
                    self.update(name, generation, |server| server.prompts = prompts);
                }
                // resources 不缓存清单：ListMcpResourcesTool 每次实时拉取。
                Notice::ListChanged(_) => {}
                // Fork (F7 PR 4): the subscribers of the notice get it on their owner's listener.
                Notice::ResourceUpdated(uri) => self.deliver_resource_notice(name, Some(uri)),
                Notice::ResourceListChanged => self.deliver_resource_notice(name, None),
                Notice::Closed {
                    reason,
                    session_expired,
                } => return (reason, session_expired),
            }
        }
        (None, false)
    }

    /// 一个服务器的连接任务：收到取消消息（重连、停用）时停下（tui-manage.md §6.1）。
    async fn run(
        self: Arc<Self>,
        workspace: WorkspaceRef,
        config: McpServer,
        generation: u64,
        cancel: CancellationToken,
    ) {
        tokio::select! {
            () = cancel.cancelled() => {}
            () = self.clone().connect(workspace, config, generation) => {}
        }
    }

    /// Fork (`specs/fork-rust-mcp-isolation.md`): opens the connection of `attempt` (`config` with the OAuth bearer applied).
    /// A workspace-isolated server of a session manager joins the shared connection of its workspace; any other server
    /// opens its own.
    async fn open_connection(
        &self,
        pipe: &connection::Pipe<'_>,
        config: &McpServer,
        attempt: &McpServer,
        timeout: Duration,
    ) -> Result<Session, connection::ConnectFailure> {
        let open = connection::open(
            pipe,
            &self.spawner,
            attempt,
            timeout,
            &self.settings.client_version,
        );
        match self.shared.get() {
            Some((hub, workspace)) if shares_connection(config) => {
                hub.acquire(shared_key(workspace, config), open).await
            }
            _ => open.await,
        }
    }

    /// 连接与重连（ext.md §3.3）：首次连接失败即失败；连上后断开时 stdio 失败，HTTP / SSE 退避重连。
    async fn connect(self: Arc<Self>, workspace: WorkspaceRef, config: McpServer, generation: u64) {
        // Fork (F3): a NodeHelper server reconnects like a remote one, so a helper crash or reclaim is retried with backoff
        // (each reconnect starts the next helper generation) instead of failing for good as a stdio server does.
        let remote = !matches!(config.transport, McpTransportConfig::Stdio { .. });
        let timeout = Duration::from_millis(self.settings.connect_timeout_for(config.options));
        let name = config.name.clone();
        let mut connected_once = false;
        let mut attempts = 0;
        let mut refreshed_on_challenge = false;
        loop {
            let pipe = connection::Pipe {
                local: &self.transport,
                machines: self.machines.get(),
                workspace: &workspace,
            };
            let attempt = self.with_oauth_bearer(&config).await;
            let reason = match self
                .open_connection(&pipe, &config, &attempt, timeout)
                .await
            {
                Ok(session) => {
                    connected_once = true;
                    attempts = 0;
                    let (reason, expired) = self.serve(&name, generation, session).await;
                    // `-p` 里 stdio 断开：工具留着，等下次调用再连（ext.md §3.3.3）。
                    if !remote && self.print.load(Ordering::Relaxed) {
                        let mut wake = None;
                        self.update(&name, generation, |server| {
                            server.status = McpStatus::Connected { dormant: true };
                            server.client = None;
                            wake = Some(server.wake.clone());
                        });
                        let Some(wake) = wake else { return };
                        tracing::info!(
                            server = name,
                            "MCP server closed; reconnecting on the next call"
                        );
                        wake.notified().await;
                        continue;
                    }
                    self.update(&name, generation, |server| {
                        // stdio 不重连：下面马上记为失败。
                        server.status = McpStatus::Pending {
                            reconnecting: remote,
                            expired,
                        };
                        server.client = None;
                        server.tools.clear();
                    });
                    reason.unwrap_or_else(|| "connection closed".to_owned())
                }
                Err(failure) => {
                    // One refresh-and-retry per 401 (SDK `onUnauthorized`); a second 401 starts the flow.
                    let refresh = if refreshed_on_challenge {
                        None
                    } else {
                        self.refresh_on_challenge(&config, &failure).await
                    };
                    match refresh {
                        Some(ChallengeRefresh::Retry) => {
                            refreshed_on_challenge = true;
                            continue;
                        }
                        // Keep the credentials and report the failure: the grant is not known to be invalid.
                        Some(ChallengeRefresh::Failed) => {}
                        Some(ChallengeRefresh::Reauthorize) | None => {
                            self.start_oauth_on_challenge(&config, &failure).await;
                        }
                    }
                    failure.reason
                }
            };
            if !remote || !connected_once || attempts >= MAX_RECONNECTS {
                tracing::warn!(
                    server = name,
                    reason = logged_reason(&reason),
                    "MCP server failed"
                );
                self.update(&name, generation, |server| {
                    server.status = McpStatus::Failed { reason };
                    server.client = None;
                    server.tools.clear();
                });
                return;
            }
            let backoff = (INITIAL_BACKOFF_MS << attempts).min(MAX_BACKOFF_MS);
            attempts += 1;
            tracing::info!(
                server = name,
                attempts,
                backoff,
                "reconnecting the MCP server"
            );
            tokio::time::sleep(Duration::from_millis(backoff)).await;
        }
    }
}

/// Fork: whether sessions of one workspace share the connection of `config`. A helper-hosted server is shared as it was
/// when a workspace held one group: the helper is the one that partitions its servers by session.
fn shares_connection(config: &McpServer) -> bool {
    config.options.isolation == super::config::McpIsolation::Workspace
        || config.transport == McpTransportConfig::NodeHelper
}

/// Fork: the pool key of Node (`connectionKey`): server name, workspace key and the config that decides the connection.
/// The transport is serialized in full (its `Debug` hides the secrets that make two configs differ).
fn shared_key(workspace: &str, config: &McpServer) -> super::shared::Key {
    let fingerprint =
        serde_json::to_string(&(&config.transport, config.machine.remote())).unwrap_or_default();
    (workspace.to_owned(), config.name.clone(), fingerprint)
}

/// The workspace, the servers (each with whether it is registered disabled) and the plugin ids of a template.
pub(crate) type Template = (
    Option<WorkspaceRef>,
    Vec<(McpServer, bool)>,
    Vec<(String, String)>,
);

/// MCP 连接管理。
pub struct McpManager(pub(super) Arc<Inner>);

impl McpManager {
    /// PR2 hook: rebuild the handle from the shared state (the reconnect task holds a weak reference).
    pub(super) fn from_inner(inner: Arc<Inner>) -> Self {
        Self(inner)
    }

    /// The configured MCP settings (the output budget an app-provided tool shares with the MCP tools).
    pub(crate) fn settings(&self) -> &McpSettings {
        &self.0.settings
    }
}

impl McpManager {
    pub fn new(
        transport: Arc<dyn McpTransport>,
        spawner: Spawner,
        settings: McpSettings,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let (changed, _) = watch::channel(0);
        Self(Arc::new(Inner {
            transport,
            machines: OnceLock::new(),
            oauth: OnceLock::new(),
            spawner,
            settings,
            servers: Mutex::default(),
            changed,
            workspace: Mutex::default(),
            clock,
            declared: Mutex::default(),
            noted_names: Mutex::default(),
            plugin_ids: Mutex::default(),
            print: AtomicBool::new(false),
            resources_seen: AtomicBool::new(false),
            deferred: AtomicBool::new(false),
            shared: OnceLock::new(),
            passive: AtomicBool::new(false),
            lazy: AtomicBool::new(false),
            stop: CancellationToken::new(),
        }))
    }

    /// 远端机器的注册表（R5，remote-exec.md §22.6）：`start` 之前给一次；绑定到远端机器的服务器从它取管道。F98（§25.5）：
    /// 同时跟着它的连接变化，机器进注册表时重连绑定到它的失败的服务器。
    pub fn set_machines(&self, machines: Arc<dyn EnvironmentRegistry>) {
        if self.0.machines.set(machines.clone()).is_err() {
            return;
        }
        let manager = McpManager(self.0.clone());
        let stop = self.0.stop.clone();
        self.0.spawner.spawn_resident("mcp-machines", async move {
            tokio::select! {
                () = stop.cancelled() => {}
                () = manager.follow_machines(machines) => {}
            }
        });
    }

    /// print 会话（`-p`、stream-json）：连上过的 stdio 服务器断开时不记失败，等下次调用再连（ext.md §3.3.3）。
    pub fn set_print_session(&self, print: bool) {
        self.0.print.store(print, Ordering::Relaxed);
    }

    /// Fork (specs/fork-rust-plugin-ui-tool-result.md): records which plugin declared which server (server name to plugin
    /// id), before the servers start, so a tool result's display names its plugin.
    pub fn note_plugin_ids(&self, ids: impl IntoIterator<Item = (String, String)>) {
        self.0.plugin_ids.lock_unpoisoned().extend(ids);
    }

    /// 开始连接（每个服务器一个常驻任务，不等待）。同名的服务器只连一次。
    pub fn start(&self, workspace: WorkspaceRef, servers: Vec<McpServer>) {
        *self.0.workspace.lock_unpoisoned() = Some(workspace.clone());
        // Node drops the retired CUA entries from every effective server set (`isRetiredCuaMcpServer`).
        for config in servers
            .into_iter()
            .filter(|server| !is_retired_cua_server(server))
        {
            let cancel = {
                let mut known = self.0.servers();
                if known.contains_key(&config.name) {
                    continue;
                }
                let mut server = Server::new(config.clone(), McpStatus::CONNECTING);
                let cancel = server.cancel.clone();
                // Fork (F3 "Lazy start"): a helper-hosted server connects when a session first needs its tools, so
                // the helper does not start at boot. A lazy manager defers every server the same way.
                server.deferred = config.transport == McpTransportConfig::NodeHelper
                    || self.0.lazy.load(Ordering::Acquire);
                let deferred = server.deferred;
                known.insert(config.name.clone(), server);
                if self.0.passive.load(Ordering::Acquire) {
                    continue;
                }
                if deferred {
                    self.0.deferred.store(true, Ordering::Release);
                    continue;
                }
                cancel
            };
            let task = self.0.clone().run(workspace.clone(), config, 0, cancel);
            self.0.spawner.spawn_resident("mcp-connection", task);
        }
        self.0.changed.send_modify(|version| *version += 1);
    }

    /// Fork (specs/fork-rust-desktop-lazy-mcp.md): servers that `start` registers later connect on the first tool
    /// snapshot or MCP status listing instead of at once. Set before `start`.
    pub fn set_lazy_start(&self) {
        self.0.lazy.store(true, Ordering::Release);
    }

    /// Fork (`specs/fork-rust-mcp-isolation.md`): makes this manager a template: `start` records its servers and
    /// connects none. A session of the workspace gets a manager of its own, forked from the template.
    pub(crate) fn set_passive(&self) {
        self.0.passive.store(true, Ordering::Release);
    }

    pub(crate) fn is_passive(&self) -> bool {
        self.0.passive.load(Ordering::Acquire)
    }

    /// Fork: this manager serves one session and shares workspace-isolated connections through `hub`.
    pub(crate) fn set_shared(&self, hub: Arc<super::shared::SharedConnections>, workspace: String) {
        let _ = self.0.shared.set((hub, workspace));
    }

    /// Fork: a manager that serves one session (shut down when the session closes).
    pub(crate) fn is_session_owned(&self) -> bool {
        self.0.shared.get().is_some()
    }

    /// Fork: the servers this manager was started with (the template of a session fork): each config and whether it is
    /// registered disabled, with the workspace and the plugin ids.
    pub(crate) fn template(&self) -> Template {
        let servers = self
            .0
            .servers()
            .values()
            .map(|server| (server.config.clone(), server.status == McpStatus::Disabled))
            .collect();
        let plugins = self
            .0
            .plugin_ids
            .lock_unpoisoned()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        (self.0.workspace.lock_unpoisoned().clone(), servers, plugins)
    }

    /// 有 resources 能力的服务器时先是三个资源工具，然后是已连接的服务器的工具（按名字排序）。
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        tools_of(&self.0, &self.0.servers())
    }

    pub fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        // 旧名按 kernel-api 的旧名表也能找到（资源工具的 `ListMcpResources` 等，与内置工具的查找相同）。
        self.tools()
            .into_iter()
            .find(|tool| rust_cli_kernel_api::tool::answers_to(tool.as_ref(), name))
    }

    /// 已连接、有 instructions 的服务器，按名字排序：`## <server>\n<instructions>`（ext.md §3.6）。
    pub fn instructions(&self) -> Vec<ListingEntry> {
        instructions_of(&self.0.servers())
    }

    /// 每个服务器的状态（按名字排序）。
    #[cfg(test)]
    pub(crate) fn status(&self) -> Vec<(String, McpStatus)> {
        self.0
            .servers()
            .values()
            .map(|server| (server.config.name.clone(), server.status.clone()))
            .collect()
    }

    /// `/mcp` 与 `/status` 的快照（docs/specs/rust-cli/tui-display.md §3.4）：状态、失败原因、已连接时的工具数。
    pub fn server_infos(&self) -> Vec<McpServerInfo> {
        self.0.wake_deferred();
        self.0
            .servers()
            .values()
            .map(|server| {
                let reason = match &server.status {
                    McpStatus::Failed { reason } => Some(reason.clone()),
                    McpStatus::Pending { .. }
                    | McpStatus::Connected { .. }
                    | McpStatus::Disabled => None,
                };
                McpServerInfo {
                    name: server.config.name.clone(),
                    state: server.status.state(),
                    reason,
                    tools: server.tools.len(),
                    machine: server.config.machine.clone(),
                }
            })
            .collect()
    }

    /// 服务器的 prompts（`prompts/list` 的原样结果）。
    pub fn prompts(&self, server: &str) -> Vec<Value> {
        self.0
            .servers()
            .get(server)
            .map(|server| server.prompts.clone())
            .unwrap_or_default()
    }

    /// 等全部服务器离开 `Pending`（连上或失败）。
    /// Waits until no server is connecting. A deferred helper server (`start` does not spawn its task) stays `Pending`
    /// until a session first needs it, so it is not waited for: nothing in this wait can settle it.
    pub async fn wait_ready(&self) {
        let mut changes = self.0.changed.subscribe();
        loop {
            let pending = self
                .0
                .servers()
                .values()
                .any(|server| server.status.pending() && !server.deferred);
            if !pending || changes.changed().await.is_err() {
                return;
            }
        }
    }
}

/// 有 resources 能力的服务器时先是三个资源工具，然后是已连接的服务器的工具（按名字排序）。`servers` 是调用方
/// 持有的锁里的表：快照（manager_state.rs）与工具、状态在同一把锁里取。这是给模型的工具表：名字太长的工具不在里面
/// （主线程、子代理、ToolSearch 与直接调用都从这里取，ext.md §3.4）；`/mcp` 的工具数仍按服务器列出的全部工具。
fn tools_of(inner: &Arc<Inner>, servers: &BTreeMap<String, Server>) -> Vec<Arc<dyn Tool>> {
    let connected = || servers.values().filter(|server| server.status.connected());
    // 资源工具：有 resources 能力的服务器连上过一次之后一直在（服务器断开不撤回，ext.md §3.3.3）。
    let seen = inner.resources_seen.load(Ordering::Relaxed);
    let mut tools: Vec<Arc<dyn Tool>> = if seen || connected().any(|server| server.resources) {
        resources::tools(Arc::downgrade(inner))
    } else {
        Vec::new()
    };
    let mut own: Vec<Arc<dyn Tool>> = connected()
        .flat_map(|server| server.tools.iter())
        .filter(|tool| !name_too_long(tool.name()))
        .cloned()
        .collect();
    own.sort_by(|left, right| left.name().cmp(right.name()));
    tools.extend(own);
    tools
}

/// 已连接、有 instructions 的服务器，按名字排序：`## <server>\n<instructions>`（ext.md §3.6）。
fn instructions_of(servers: &BTreeMap<String, Server>) -> Vec<ListingEntry> {
    servers
        .values()
        .filter(|server| server.status.connected())
        .filter_map(|server| {
            let text = server.instructions.as_ref()?;
            Some(ListingEntry {
                name: server.config.name.clone(),
                line: format!("## {}\n{text}", server.config.name),
            })
        })
        .collect()
}

/// 已连接、有 resources 能力的服务器与它们的客户端（资源工具用）。
pub(crate) fn resource_servers(inner: &Inner) -> Vec<(String, Arc<Client>)> {
    inner
        .servers()
        .values()
        .filter(|server| server.status.connected() && server.resources)
        .filter_map(|server| Some((server.config.name.clone(), server.client.clone()?)))
        .collect()
}

#[path = "manager_control.rs"]
mod control;

#[path = "manager_state.rs"]
mod state;

#[path = "manager_reconcile.rs"]
mod reconcile;
pub use reconcile::Reconciled;

/// 失败原因写进日志的部分：前 300 个字符（与 `tool.failed` 相同，logging.md §4）。
///
/// 缺陷修复 R2-14：原来整段按 warn 记日志；HTTP 错误的原因带最多 64 KiB 的响应体（net
/// `ERROR_BODY_LIMIT`）。界面上的原因（`McpStatus::Failed`）不截断。
///
/// 截取只定义在 base 的 `log_text::head`（F58：以前这里与 query 各写一份）。
pub(crate) fn logged_reason(reason: &str) -> String {
    rust_cli_base::log_text::head(reason)
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "manager_names_tests.rs"]
mod names_tests;

#[cfg(test)]
#[path = "manager_dormant_tests.rs"]
mod dormant_tests;

#[cfg(test)]
#[path = "manager_lazy_tests.rs"]
mod lazy_tests;

#[cfg(test)]
#[path = "manager_machines_tests.rs"]
mod machines_tests;
