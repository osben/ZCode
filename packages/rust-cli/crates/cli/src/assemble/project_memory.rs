//! Fork (specs/fork-rust-project-memory.md, slice 2): the project memory port of the desktop app-server.
//!
//! The context assembler asks it per request. The answer is Node's `resolveEnabledProjectMemoryRoot` and everything frozen
//! with it when a session's runtime is created: the Host's switch and `memoryIndexAsContext` (the table slice 1 filled), the
//! root of the session's listed workspace, and the `memory-guidance` override file.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_base::secret::EnvSnapshot;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::model::QuerySource;
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::project_memory::{
    MemoryGate, MemoryRoots, ProjectMemory, ProjectMemoryGates,
};
use rust_cli_kernel_api::store::{SessionWorkspace, StoreError, StoreQueries};
use rust_cli_memory::{ProjectMemoryRoot, load_memory_overrides};

/// Where a session's listed workspace comes from (the store's row, or the draft a row will hold).
#[async_trait]
pub(crate) trait SessionWorkspaces: Send + Sync {
    async fn workspace(&self, session: &SessionId) -> Result<Option<SessionWorkspace>, StoreError>;
}

#[async_trait]
impl<T: StoreQueries + ?Sized> SessionWorkspaces for T {
    async fn workspace(&self, session: &SessionId) -> Result<Option<SessionWorkspace>, StoreError> {
        self.session_workspace(session).await
    }
}

pub(crate) struct ProjectRoots {
    pub(crate) gates: Arc<ProjectMemoryGates>,
    pub(crate) workspaces: Arc<dyn SessionWorkspaces>,
    /// `features.memory` and `memory.use` together (either off closes the gate).
    pub(crate) enabled: bool,
    /// Node's `memory.cliStorageRoot`; None without a storage root.
    pub(crate) cli_root: Option<PathBuf>,
    /// The user's home for the override files; None skips them.
    pub(crate) home: Option<PathBuf>,
}

/// Node `getCliStorageRoot`: the storage root itself when its last segment is `cli`, else its `cli` directory.
pub(crate) fn cli_storage_root(storage_root: &Path) -> PathBuf {
    if storage_root.file_name().is_some_and(|name| name == "cli") {
        storage_root.to_path_buf()
    } else {
        storage_root.join("cli")
    }
}

/// Node `resolveUserHomeDir`: `HOME`, then `USERPROFILE` (trimmed, empty is unset), then the system home.
pub(crate) fn overrides_home(env: &EnvSnapshot) -> Option<PathBuf> {
    env.text(rust_cli_base::names::env::HOME)
        .or_else(|| env.text(rust_cli_base::names::env::USERPROFILE))
        .map(PathBuf::from)
        .or_else(|| {
            rust_cli_paths::home_dir_with(
                |name| env.get(name).map(std::ffi::OsString::from),
                super::setup::windows_profile,
            )
            .ok()
        })
}

impl ProjectRoots {
    /// The session's project memory root when its gate is open (Node `resolveEnabledProjectMemoryRoot`), and the Host's
    /// frozen values with it. The directory is not touched.
    async fn open_root(
        &self,
        session: &SessionId,
    ) -> Option<(
        ProjectMemoryRoot,
        rust_cli_kernel_api::project_memory::HostMemory,
    )> {
        if !self.gates.registered(session) {
            return None;
        }
        let host = self.gates.host(session);
        let gate = MemoryGate {
            host: host.enabled,
            feature: self.enabled,
            use_memory: true,
            // The assembler has dropped an incognito session without `memory` before it asks.
            incognito_keeps_memory: true,
            main_equivalent: self.gates.is_root(session),
            has_storage_root: self.cli_root.is_some(),
            // The app-server runs on a local primary environment only (`Primary::LocalOnly`).
            local_primary: true,
        };
        if !gate.is_open() {
            return None;
        }
        let cli_root = self.cli_root.as_deref()?;
        // The listed workspace, never the directory the session runs in (an execution worktree).
        let workspace = match self.workspaces.workspace(session).await {
            Ok(Some(workspace)) => workspace,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(
                    event = "memory.project.workspace_unavailable",
                    error = %error,
                    "the session's workspace could not be read; it gets no project memory"
                );
                return None;
            }
        };
        let root = ProjectMemoryRoot::resolve(
            cli_root,
            workspace.identity.as_deref(),
            &workspace.directory,
            cfg!(windows),
        );
        Some((root, host))
    }
}

/// Fork (slice 3): the write boundary asks for the same root, per session and live, so no second registry of sessions exists.
/// A fork and a side chat are their own root (`ProjectMemoryGates::is_root`); a subagent or workflow child has none here.
pub(crate) struct ProjectFileRoots(pub(crate) Arc<ProjectRoots>);

#[async_trait]
impl rust_cli_kernel_api::memory_files::MemoryFileRoots for ProjectFileRoots {
    async fn root(&self, session: &SessionId) -> Option<String> {
        let (root, _) = self.0.open_root(session).await?;
        Some(root.dir().to_string_lossy().into_owned())
    }
}

#[async_trait]
impl MemoryRoots for ProjectRoots {
    async fn project(&self, request: &ContextRequest) -> Option<ProjectMemory> {
        // A child of an agent, a workflow child or a side request has no project memory (Node's task type).
        let main_request = request.agent.is_none()
            && matches!(
                request.source,
                QuerySource::MainThread | QuerySource::Compact
            );
        if !main_request {
            return None;
        }
        let (root, host) = self.open_root(&request.session).await?;
        // Node creates the directory at context initialization and only logs a failure; the prompt names the root anyway.
        if let Err(error) = rust_cli_fs::create_dir_all(root.dir()).await {
            tracing::warn!(
                event = "memory.project.mkdir_failed",
                path = %root.dir().display(),
                error = %error,
                "the project memory directory could not be created"
            );
        }
        let guidance = match &self.home {
            Some(home) => load_memory_overrides(home).await.guidance,
            None => None,
        };
        Some(ProjectMemory {
            root: root.dir().to_path_buf(),
            index_as_context: host.index_as_context,
            guidance,
        })
    }
}

#[cfg(test)]
#[path = "project_memory_tests.rs"]
mod tests;
