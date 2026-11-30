//! Fork: the app-server's language-server host (specs/fork-rust-lsp.md), Node bootstrap `app/lsp-runtime-hub.ts`:
//! the process-wide pool and documents, one [`runtime::session::SessionLsp`] per session, the status overlay and the
//! preferences sidecar shared with Node.

mod installed;
mod preferences;
mod runtime;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_base::secret::EnvSnapshot;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_ext::plugins::lsp::{declared, resolve, resolve_conflicts};
use rust_cli_ext::plugins::template::{VariableContext, sanitize_plugin_id};
use rust_cli_ext::plugins::{Plugin, load_all};
use rust_cli_kernel_api::env::{EnvPath, ReadFile, WorkspaceRef};
use rust_cli_kernel_api::env_files::{PathStyle, StatFile};
use rust_cli_kernel_api::ids::{EnvironmentId, SessionId};
use rust_cli_kernel_api::incognito::{IncognitoKey, IncognitoProfiles};
use rust_cli_kernel_api::lsp::{
    CodeIntelligence, FileMutation, LanguageServers, LspOutput, LspPreferences,
    LspPreferencesPatch, LspQuery, LspQueryError, LspServerStatus, LspStatus, LspWorkspace,
};
use rust_cli_kernel_api::machine::Files;
use rust_cli_kernel_api::remote_identity::is_remote_workspace_identity;
use rust_cli_kernel_api::store::StoreQueries;
use rust_cli_paths::StoragePaths;
use serde_json::{Map, Value};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use self::preferences::PreferencesStore;
use self::runtime::documents::{Disk, Documents, Snapshot};
use self::runtime::pool::{Limits, Pool, ServerKey, Status, merge_env};
use self::runtime::process::Launcher;
pub(crate) use self::runtime::process::LedgerLauncher;
use self::runtime::server::Registry;
use self::runtime::session::{InstallProbe, SessionLsp, Shared, SharedPreferences};
use crate::config::{ConfigInputs, plugin_view};

/// What the host needs from the app-server assembly.
pub(crate) struct HostInputs {
    /// The local machine's files (plugins and project config are local in the app-server).
    pub(crate) files: Arc<dyn Files>,
    pub(crate) environment: EnvironmentId,
    pub(crate) paths: StoragePaths,
    pub(crate) process_env: EnvSnapshot,
    /// The desktop surface has the App's view host (plugin admission, as for sessions).
    pub(crate) view_host: bool,
    /// `<cliStorageRoot>/fork_lsp_preferences.json`.
    pub(crate) preferences: PathBuf,
    /// Starts the server processes (the process ledger in production).
    pub(crate) launcher: Arc<dyn Launcher>,
    /// The session's workspace key (the pool identity); without it the workspace root is the identity.
    pub(crate) store: Option<Arc<dyn StoreQueries>>,
    /// `--plugin-dir` entries of a plain CLI run, resolved on the primary env (the sessions' `ExtConfig.plugin_dirs`):
    /// the session plugins `load_all` gets. Empty for the app-server.
    pub(crate) session_dirs: Vec<EnvPath>,
    /// The `--settings` layer of a plain CLI run (the sessions' config flag layer). `None` for the app-server.
    pub(crate) flag: Option<Map<String, Value>>,
}

/// The process's language-server host for an entry that has opened its primary env (specs/fork-rust-lsp.md "Plain CLI
/// runs" and "Owners"), or `None` for a remote primary. The sidecar's root follows the startup config's `storage.dir`,
/// as Node's protocol entry resolves it once. `--plugin-dir` entries resolve the way the sessions' extensions resolve
/// them (against the primary workspace on the primary env) and `--settings` is the one the config assembly read, so
/// the host declares what a session loads. The caller sets the result as `spec.code_intelligence`.
pub(crate) fn for_run(
    spec: &crate::assemble::Controller,
    opened: &crate::assemble::Opened,
    facts: &crate::process::facts::Facts,
    paths: &StoragePaths,
) -> Option<Arc<Host>> {
    let preferences = paths.lsp_preferences(
        opened.config.storage.dir.as_deref(),
        std::path::Path::new(opened.workspace.root.as_str()),
    );
    let ledger =
        rust_cli_proc::ledger::Ledger::open(rust_cli_proc::private::user_dir(&facts.process.temp));
    Host::for_primary(
        opened.deployment.primary_is_local(),
        HostInputs {
            files: opened.primary.files().clone(),
            environment: opened.workspace.environment.clone(),
            paths: paths.clone(),
            process_env: facts.process.env.clone(),
            view_host: spec.desktop_context,
            preferences: preferences.as_path().to_path_buf(),
            launcher: Arc::new(LedgerLauncher::new(ledger)),
            store: Some(opened.store.clone()),
            session_dirs: spec
                .cli
                .plugin_dirs
                .iter()
                .map(|dir| opened.primary_paths.resolve(&opened.workspace, dir))
                .collect(),
            flag: opened.resolved.settings.clone(),
        },
    )
}

/// Node `cli/src/shutdown.ts`: the cap on the exit cleanup.
const EXIT_CLEANUP_CAP: std::time::Duration = std::time::Duration::from_secs(6);

/// The TUI's and `-p`'s exit step (specs/fork-rust-lsp.md "Plain CLI runs"): stop every server gracefully, within the
/// cleanup cap. One server may need up to twice its `shutdownTimeout` (the request, then the wait), so the cap can fire
/// first; the stop future is then dropped, and the process-group kill of the ledger's `Tracked` drop at teardown ends
/// what is left (the ledger's sweep after a hard kill).
pub(crate) async fn stop_at_exit(host: Option<&Arc<Host>>) {
    let Some(host) = host else {
        return;
    };
    if tokio::time::timeout(EXIT_CLEANUP_CAP, host.shutdown())
        .await
        .is_err()
    {
        tracing::warn!(
            event = "core.lsp.warn",
            operation = "shutdown",
            "stopping the language servers exceeded the exit cleanup cap"
        );
    }
}

/// A session's runtime, created on its first prewarm or mutation; `None` inside: no server is declared there.
type SessionSlot = (String, Arc<OnceCell<Option<Arc<SessionLsp>>>>);

/// Node `isLspCommandInstalled` over the stdio-server env plus the server's own (the same probe as `lsp/status`).
struct CommandProbe {
    base_env: Vec<(String, String)>,
}

#[async_trait]
impl InstallProbe for CommandProbe {
    async fn installed(&self, server: &rust_cli_ext::plugins::lsp::ResolvedLspServer) -> bool {
        let env = merge_env(&self.base_env, &server.env, cfg!(windows));
        installed::installed(&server.command, &env).await
    }
}

/// A session's `LSP` tool availability and the workspace it is computed for. The entry exists from the settle's start
/// (`available: None` while it computes) until `session_closed`; a settle or refresh whose entry is gone neither
/// stores an answer nor creates the session's runtime.
struct ToolFact {
    workspace: WorkspaceRef,
    available: Option<bool>,
}

pub(crate) struct Host {
    inputs: HostInputs,
    preferences: PreferencesStore,
    /// The stdio-server projection of the process env: the base of every server's env and of the install probe.
    base_env: Vec<(String, String)>,
    shared: Shared,
    loaded: OnceCell<()>,
    sessions: Mutex<HashMap<SessionId, SessionSlot>>,
    /// Whether each session is offered the `LSP` tool (specs/fork-rust-lsp.md "When the tool is offered"): computed by
    /// the first `settle_tool` for the session's workspace and by every preference write, read by `tool_offered`.
    tool_facts: Mutex<HashMap<SessionId, ToolFact>>,
    /// Bumped by every preference write. A settle or refresh stores its answer only while no write landed during its
    /// computation (Node serializes them in `lspPreferenceQueues` "so an older availability result cannot win"): a
    /// settle that probed before a write would otherwise store its older answer after the write's refresh skipped it.
    tool_generation: std::sync::atomic::AtomicU64,
    /// The runtime's incognito profiles (`CodeIntelligence::set_incognito`).
    incognito: std::sync::OnceLock<IncognitoProfiles>,
}

impl Host {
    pub(crate) fn new(inputs: HostInputs) -> Self {
        let preferences = PreferencesStore::new(inputs.preferences.clone());
        let windows = cfg!(windows);
        let base_env: Vec<(String, String)> =
            rust_cli_env_local::stdio_server_env(inputs.process_env.vars())
                .into_iter()
                .collect();
        let shared = Shared {
            pool: Pool::new(
                Arc::clone(&inputs.launcher),
                base_env.clone(),
                windows,
                Limits::default(),
            ),
            documents: Documents::new(windows),
            preferences: SharedPreferences::default(),
            probe: Arc::new(CommandProbe {
                base_env: base_env.clone(),
            }),
        };
        Self {
            inputs,
            preferences,
            base_env,
            shared,
            loaded: OnceCell::new(),
            sessions: Mutex::default(),
            tool_facts: Mutex::default(),
            tool_generation: std::sync::atomic::AtomicU64::new(0),
            incognito: std::sync::OnceLock::new(),
        }
    }

    /// The host of a TUI or `-p` run (specs/fork-rust-lsp.md "Plain CLI runs"): only a local primary env has one, since
    /// the machine's files and processes are the controller's only then.
    pub(crate) fn for_primary(primary_is_local: bool, inputs: HostInputs) -> Option<Arc<Self>> {
        primary_is_local.then(|| Arc::new(Self::new(inputs)))
    }

    /// Node `lsp-session.ts` close: every server stops gracefully (each within its own `shutdownTimeout`). The entry
    /// bounds the wait; a second call finds nothing running.
    pub(crate) async fn shutdown(&self) {
        self.shared.pool.stop_all().await;
    }

    /// Node `isAvailable` for the session's runtime: enabled, and a declared server of the workspace is installed.
    async fn tool_available(&self, session: &SessionId, workspace: &WorkspaceRef) -> bool {
        if !self.current().await.enabled {
            return false;
        }
        let open = || self.tool_tracked(session, workspace);
        match self.session_while(session, workspace, open).await {
            Some(runtime) => runtime.any_installed().await,
            None => false,
        }
    }

    /// The session still has a fact entry for the workspace (it was not closed and did not move meanwhile).
    fn tool_tracked(&self, session: &SessionId, workspace: &WorkspaceRef) -> bool {
        self.tool_facts
            .lock_unpoisoned()
            .get(session)
            .is_some_and(|fact| fact.workspace == *workspace)
    }

    /// Node `applyLspPreferences` for every runtime: each session's fact is recomputed before the write answers. A
    /// later write that lands while probing makes it compute again, so the stored answer is never older than this
    /// write.
    async fn refresh_tool_facts(&self) {
        let known: Vec<(SessionId, WorkspaceRef)> = self
            .tool_facts
            .lock_unpoisoned()
            .iter()
            // A pending settle sees the write's generation and computes again.
            .filter(|(_, fact)| fact.available.is_some())
            .map(|(session, fact)| (session.clone(), fact.workspace.clone()))
            .collect();
        for (session, workspace) in known {
            loop {
                let generation = self.tool_generation();
                let available = self.tool_available(&session, &workspace).await;
                let mut facts = self.tool_facts.lock_unpoisoned();
                let Some(fact) = facts
                    .get_mut(&session)
                    .filter(|fact| fact.workspace == workspace && fact.available.is_some())
                else {
                    // Closed, or a settle for another workspace owns the fact now.
                    break;
                };
                if self.tool_generation() == generation {
                    fact.available = Some(available);
                    break;
                }
            }
        }
    }

    fn tool_generation(&self) -> u64 {
        self.tool_generation
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Node `getPreferences`: the cached preferences, loaded from the sidecar on first use and refreshed by every
    /// protocol read and write.
    async fn current(&self) -> LspPreferences {
        self.loaded
            .get_or_init(|| async {
                self.preferences
                    .load_and(|loaded| self.remember(loaded))
                    .await;
            })
            .await;
        self.shared.preferences.lock_unpoisoned().clone()
    }

    fn remember(&self, prefs: &LspPreferences) {
        *self.shared.preferences.lock_unpoisoned() = prefs.clone();
    }

    /// The session's runtime for `workspace`; a session that moved to another root gets a new one.
    async fn session(
        &self,
        session: &SessionId,
        workspace: &WorkspaceRef,
    ) -> Option<Arc<SessionLsp>> {
        self.session_while(session, workspace, || true).await
    }

    /// [`Self::session`] while `open` holds, checked under the slot lock: `session_closed` removes what `open` reads
    /// before the slot, so a closed session's slot is never created again.
    async fn session_while(
        &self,
        session: &SessionId,
        workspace: &WorkspaceRef,
        open: impl Fn() -> bool,
    ) -> Option<Arc<SessionLsp>> {
        let root = workspace.root.as_str().to_owned();
        let cell = {
            let mut sessions = self.sessions.lock_unpoisoned();
            if !open() {
                return None;
            }
            let slot = sessions
                .entry(session.clone())
                .or_insert_with(|| (root.clone(), Arc::default()));
            if slot.0 != root {
                *slot = (root.clone(), Arc::default());
            }
            Arc::clone(&slot.1)
        };
        cell.get_or_init(|| async {
            // The host serves its own machine only.
            if workspace.environment != self.inputs.environment {
                return None;
            }
            // Node's plugin discovery yields no LSP servers for an incognito session without plugins.
            if self
                .incognito
                .get()
                .is_some_and(|profiles| profiles.excludes(session, IncognitoKey::Plugins))
            {
                return None;
            }
            let servers = self.servers(&root).await;
            if servers.is_empty() {
                return None;
            }
            let identity = match &self.inputs.store {
                Some(store) => match store.session_workspace_key(session).await {
                    Ok(identity) => identity,
                    Err(error) => {
                        // The root becomes this session's key; status for an identity would not see its servers.
                        tracing::warn!(event = "core.lsp.warn", operation = "workspace_key", %error, "LSP operation failed");
                        None
                    }
                },
                None => None,
            };
            // Node `create-app.ts` declares no servers for a remote workspace identity (the raw value, untrimmed).
            if identity.as_deref().is_some_and(is_remote_workspace_identity) {
                return None;
            }
            let key = ServerKey {
                identity: identity
                    .map(|identity| identity.trim().to_owned())
                    .filter(|identity| !identity.is_empty())
                    .unwrap_or_else(|| root.clone()),
                workspace: root.clone(),
            };
            let disk = Arc::new(FilesDisk {
                files: Arc::clone(&self.inputs.files),
                workspace: workspace.clone(),
            });
            Some(SessionLsp::new(
                self.shared.clone(),
                Registry::new(servers),
                key,
                disk,
            ))
        })
        .await
        .clone()
    }

    /// The servers the enabled plugins declare for `workspace` (Node `resolveZCodePlugins({workingDirectory})
    /// .lspServers`), recomputed on every call.
    async fn servers(&self, workspace: &str) -> Vec<rust_cli_ext::plugins::lsp::ResolvedLspServer> {
        // Node `resolve(workingDirectory)`: the path config discovery and templates see.
        let workspace = PathStyle::infer(workspace).normalize(workspace);
        let workspace = workspace.as_str();
        let reference = WorkspaceRef {
            environment: self.inputs.environment.clone(),
            root: EnvPath::new(workspace),
        };
        let view = plugin_view(&ConfigInputs {
            files: self.inputs.files.as_ref(),
            workspace: &reference,
            paths: &self.inputs.paths,
            process_env: &self.inputs.process_env,
            flag: self.inputs.flag.as_ref(),
            project_is_local: true,
        })
        .await;
        let mut sources = view.sources;
        sources.view_host = self.inputs.view_host;
        let plugins = load_all(
            self.inputs.files.as_ref(),
            &reference,
            &self.inputs.session_dirs,
            &sources,
        )
        .await
        .plugins;
        let empty = Map::new();
        let mut servers = Vec::new();
        for plugin in &plugins.0 {
            let definitions = declared(self.inputs.files.as_ref(), &reference, plugin).await;
            if definitions.is_empty() {
                continue;
            }
            let context = VariableContext {
                plugin,
                data_path: data_path(&view.storage, plugin),
                env: &self.inputs.process_env,
                options: view.options.get(&plugin.id).unwrap_or(&empty),
                working_directory: workspace.to_owned(),
            };
            servers.extend(resolve(&definitions, &context));
        }
        resolve_conflicts(servers)
    }
}

/// Node `dataPath`: `<plugin storage>/data/<sanitized id>`.
fn data_path(storage: &rust_cli_paths::StoragePath, plugin: &Plugin) -> String {
    storage
        .as_path()
        .join("data")
        .join(sanitize_plugin_id(&plugin.id))
        .to_string_lossy()
        .into_owned()
}

/// Node `toStatusEntry`: the pool entry of the same server and key, when there is one.
fn entry(
    server: rust_cli_ext::plugins::lsp::ResolvedLspServer,
    prefs: &LspPreferences,
    installed: bool,
    running: Option<&Status>,
) -> LspServerStatus {
    let diagnostics_after_edit = prefs
        .diagnostics_after_edit
        .get(&server.id)
        .and_then(Value::as_bool)
        .unwrap_or(server.diagnostics_after_edit);
    LspServerStatus {
        extensions: server
            .extension_to_language
            .into_iter()
            .map(|(extension, _)| extension)
            .collect(),
        server_id: server.id,
        plugin_id: server.plugin_id,
        server_name: server.server_name,
        command: server.command,
        installed,
        state: match running {
            Some(running) => running.state.as_str(),
            None if installed => "stopped",
            None => "not_installed",
        },
        diagnostics_mode: if running.is_some_and(|running| running.pull) {
            "pull"
        } else {
            "unknown"
        },
        diagnostics_after_edit,
        restarts: running.map_or(0, |running| {
            u32::try_from(running.restarts).unwrap_or(u32::MAX)
        }),
        last_error_code: running
            .and_then(|running| running.last_error_code)
            .map(str::to_owned),
    }
}

/// The workspace's files through the Files port (Node `LspFileSystem`).
struct FilesDisk {
    files: Arc<dyn Files>,
    workspace: WorkspaceRef,
}

#[async_trait]
impl Disk for FilesDisk {
    async fn stat(&self, path: &str) -> Result<Snapshot, String> {
        let request = StatFile {
            path: EnvPath::new(path),
        };
        match self.files.stat(&self.workspace, request).await {
            Ok(Some(stat)) => Ok(Snapshot {
                size: stat.size,
                mtime_ms: Some(stat.mtime_ms),
            }),
            Ok(None) => Err("ENOENT".to_owned()),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn read(&self, path: &str) -> Result<String, String> {
        let request = ReadFile {
            path: EnvPath::new(path),
        };
        let content = self
            .files
            .read_file(&self.workspace, request)
            .await
            .map_err(|error| error.to_string())?;
        Ok(String::from_utf8_lossy(&content.bytes).into_owned())
    }
}

#[async_trait]
impl LanguageServers for Host {
    async fn preferences(&self) -> Result<LspPreferences, String> {
        // Remembered inside the store's turn: a read that started before a write cannot overwrite what it published.
        Ok(self
            .preferences
            .load_and(|prefs| self.remember(prefs))
            .await)
    }

    /// Node `applyPreferences`: turning code intelligence off stops every server.
    async fn set_preferences(&self, patch: LspPreferencesPatch) -> Result<LspPreferences, String> {
        // Remembered before `stop_all`: the pool reads the switch under the lock `stop_all` takes.
        let prefs = self
            .preferences
            .update_and(&patch, |prefs| self.remember(prefs))
            .await?;
        self.tool_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if !prefs.enabled {
            self.shared.pool.stop_all().await;
        }
        self.refresh_tool_facts().await;
        Ok(prefs)
    }

    async fn status(&self, workspace: &LspWorkspace) -> Result<LspStatus, String> {
        let prefs = self
            .preferences
            .load_and(|prefs| self.remember(prefs))
            .await;
        // The pool key (identity and root), never the path alone.
        let key = ServerKey {
            identity: workspace
                .identity
                .as_deref()
                .map(str::trim)
                .filter(|identity| !identity.is_empty())
                .unwrap_or(&workspace.path)
                .to_owned(),
            workspace: workspace.path.clone(),
        };
        let live: Vec<Status> = self
            .shared
            .pool
            .status()
            .into_iter()
            .filter(|status| status.key == key)
            .collect();
        let mut servers = Vec::new();
        for server in self.servers(&workspace.path).await {
            let env = merge_env(&self.base_env, &server.env, cfg!(windows));
            let found = installed::installed(&server.command, &env).await;
            let running = live.iter().find(|status| status.server_id == server.id);
            servers.push(entry(server, &prefs, found, running));
        }
        Ok(LspStatus {
            enabled: prefs.enabled,
            servers,
        })
    }
}

#[async_trait]
impl CodeIntelligence for Host {
    async fn prewarm(&self, session: &SessionId, workspace: &WorkspaceRef, path: &str) {
        if !self.current().await.enabled {
            return;
        }
        if let Some(runtime) = self.session(session, workspace).await {
            runtime.prewarm(path);
        }
    }

    async fn file_mutated(
        &self,
        session: &SessionId,
        workspace: &WorkspaceRef,
        mutation: FileMutation,
    ) {
        if !self.current().await.enabled {
            return;
        }
        if let Some(runtime) = self.session(session, workspace).await {
            runtime.file_mutated(mutation);
        }
    }

    /// Nothing pending: no plugin is resolved and nothing waits.
    async fn edit_diagnostics(&self, session: &SessionId) -> Option<String> {
        let runtime = {
            let sessions = self.sessions.lock_unpoisoned();
            sessions.get(session)?.1.get()?.clone()?
        };
        if !runtime.has_pending() {
            return None;
        }
        runtime.edit_diagnostics().await
    }

    fn set_incognito(&self, profiles: IncognitoProfiles) {
        // The runtime sets it once; a second call keeps the first owner.
        let _ = self.incognito.set(profiles);
    }

    fn session_closed(&self, session: &SessionId) {
        // The fact first: a settle creates the runtime slot only while the fact is there (`session_while`).
        self.tool_facts.lock_unpoisoned().remove(session);
        self.sessions.lock_unpoisoned().remove(session);
    }

    async fn settle_tool(&self, session: &SessionId, workspace: &WorkspaceRef) {
        {
            let mut facts = self.tool_facts.lock_unpoisoned();
            // Node computes availability when the runtime is built and on preference writes, never per turn.
            if facts
                .get(session)
                .is_some_and(|fact| fact.workspace == *workspace && fact.available.is_some())
            {
                return;
            }
            facts.insert(
                session.clone(),
                ToolFact {
                    workspace: workspace.clone(),
                    available: None,
                },
            );
        }
        loop {
            let generation = self.tool_generation();
            let available = self.tool_available(session, workspace).await;
            let mut facts = self.tool_facts.lock_unpoisoned();
            let Some(fact) = facts
                .get_mut(session)
                .filter(|fact| fact.workspace == *workspace)
            else {
                // Closed, or settled for another workspace, while probing.
                return;
            };
            // A write landed while probing: its refresh skipped this session, so the answer may predate it.
            if self.tool_generation() == generation {
                fact.available = Some(available);
                return;
            }
        }
    }

    fn tool_offered(&self, session: &SessionId) -> bool {
        self.shared.preferences.lock_unpoisoned().enabled
            && self
                .tool_facts
                .lock_unpoisoned()
                .get(session)
                .is_some_and(|fact| fact.available == Some(true))
    }

    async fn query(
        &self,
        session: &SessionId,
        workspace: &WorkspaceRef,
        query: LspQuery,
        cancel: &CancellationToken,
    ) -> Result<LspOutput, LspQueryError> {
        let failure = |error: runtime::LspError| LspQueryError {
            code: error.code.to_owned(),
            message: error.message,
        };
        if !self.current().await.enabled {
            return Err(failure(runtime::LspError::new(
                "lsp_disabled",
                "Code intelligence is turned off",
            )));
        }
        // No declared server: Node's runtime has an empty registry, so no file has a server.
        let Some(runtime) = self.session(session, workspace).await else {
            return Err(failure(runtime::LspError::new(
                "lsp_no_server_for_file",
                format!(
                    "No language server is configured for {} on this file type",
                    query.operation.as_str()
                ),
            )));
        };
        runtime.query(&query, cancel).await.map_err(failure)
    }
}

#[cfg(test)]
#[path = "lsp_tests.rs"]
mod tests;
