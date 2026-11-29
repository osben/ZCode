//! Fork (specs/fork-rust-project-memory.md, slice 2): the memory profile of one request.
//!
//! One mechanism, two profiles. The auto profile (TUI, `-p`) is the process wide directory of
//! [`ContextConfig::memory_dir`](crate::ContextConfig). The project profile (the desktop app-server) asks the
//! [`MemoryRoots`] port, which answers per session with Node's root and the Host's frozen values. Node freezes all of that at
//! runtime creation, so an open answer is remembered for the session; a closed answer is not (the Host's answer may not
//! have been in yet).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use rust_cli_kernel_api::env::{EnvError, FileVersion, ReadFile};
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::incognito::IncognitoKey;
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::project_memory::{MemoryRoots, ProjectMemory, ReadSeed};
use rust_cli_memory::entrypoint::ENTRYPOINT;
use rust_cli_memory::format_project_memory_index;

use crate::PromptAssembler;
use crate::rules::{Kind, RuleFile, Scope};
use crate::system::ProjectFacts;

/// The project profile of a session, as the prompt and the announcement use it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectView {
    /// The root as text, without a trailing separator.
    pub root: String,
    pub index_as_context: bool,
    pub guidance: Option<String>,
}

impl ProjectView {
    fn new(memory: &ProjectMemory, overrides: bool) -> Self {
        Self {
            root: memory.root.to_string_lossy().into_owned(),
            index_as_context: memory.index_as_context,
            guidance: memory
                .guidance
                .clone()
                .filter(|text| overrides && !text.is_empty()),
        }
    }

    pub(crate) fn facts(&self) -> ProjectFacts<'_> {
        ProjectFacts {
            root: &self.root,
            guidance: self.guidance.as_deref(),
        }
    }

    /// The index file's path as the announcement and the read state name it.
    pub(crate) fn index_path(&self, style: rust_cli_kernel_api::env_files::PathStyle) -> String {
        style.join(&self.root, &[ENTRYPOINT])
    }
}

/// What a request's memory is.
pub(crate) enum MemoryView {
    /// The process wide directory of the TUI and `-p` (with a trailing separator, as the prompt shows it).
    Auto(String),
    Project(ProjectView),
}

impl MemoryView {
    pub(crate) fn project(&self) -> Option<&ProjectView> {
        match self {
            Self::Project(project) => Some(project),
            Self::Auto(_) => None,
        }
    }

    pub(crate) fn auto(&self) -> Option<&str> {
        match self {
            Self::Auto(dir) => Some(dir),
            Self::Project(_) => None,
        }
    }
}

/// A request of the session's own main loop or its compaction (not a subagent's, and not a side request).
pub(crate) fn is_main_request(request: &ContextRequest) -> bool {
    request.agent.is_none()
        && matches!(
            request.source,
            rust_cli_kernel_api::model::QuerySource::MainThread
                | rust_cli_kernel_api::model::QuerySource::Compact
        )
}

/// The open answers of the port, by session.
#[derive(Default)]
pub(crate) struct Projects(Mutex<HashMap<SessionId, ProjectMemory>>);

impl Projects {
    fn get(&self, session: &SessionId) -> Option<ProjectMemory> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .cloned()
    }

    fn insert(&self, session: SessionId, memory: ProjectMemory) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session, memory);
    }

    pub(crate) fn forget(&self, session: &SessionId) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
    }
}

/// The index file as read from the memory root.
pub(crate) enum IndexRead {
    /// No file (Node's `not_found`): nothing to announce, and an announced index counts as removed.
    Absent,
    /// The file is there but could not be read: the text that was announced stays.
    Unreadable(String),
    Found(Index),
}

pub(crate) struct Index {
    pub path: String,
    pub raw: String,
    pub version: FileVersion,
    /// Node's formatter output; empty means there is nothing to announce.
    pub formatted: String,
}

/// What to put into the read state once the announcement is decided.
pub(crate) struct IndexSeed {
    pub path: String,
    pub raw: String,
    pub version: FileVersion,
    /// Node's `isPartialView`: the announced text differs from the file.
    pub partial: bool,
}

/// The rule files of one load, with the paths that could not be read.
#[derive(Default)]
pub(crate) struct Loaded {
    pub files: Vec<RuleFile>,
    pub unreadable: Vec<String>,
    pub seed: Option<IndexSeed>,
}

impl Scope<'_> {
    /// Node `readProjectMemoryIndex`: the read of `<root>/MEMORY.md` through the local file port. Only a missing file is a
    /// removal; any other failure keeps what was announced.
    pub(crate) async fn project_index(&self, root: &ProjectView) -> IndexRead {
        let path = root.index_path(self.style);
        let request = ReadFile {
            path: rust_cli_kernel_api::env::EnvPath::new(&path),
        };
        match self.files.read_file(self.workspace, request).await {
            Ok(content) => {
                let raw = String::from_utf8_lossy(&content.bytes).into_owned();
                let formatted = format_project_memory_index(&raw);
                IndexRead::Found(Index {
                    path,
                    raw,
                    version: content.version,
                    formatted,
                })
            }
            Err(EnvError::NotFound { .. }) => IndexRead::Absent,
            Err(error) => {
                tracing::warn!(
                    event = "context.memory.index_unreadable",
                    path = %path,
                    error = %error,
                    "the project memory index could not be read"
                );
                IndexRead::Unreadable(path)
            }
        }
    }
}

impl Loaded {
    /// The AutoMem rule file and the read state seed of one index read.
    pub(crate) fn add_index(&mut self, read: IndexRead) {
        match read {
            IndexRead::Absent => {}
            IndexRead::Unreadable(path) => self.unreadable.push(path),
            IndexRead::Found(index) => {
                if index.formatted.is_empty() {
                    return;
                }
                self.seed = Some(IndexSeed {
                    path: index.path.clone(),
                    partial: index.formatted != index.raw,
                    raw: index.raw,
                    version: index.version,
                });
                self.files.push(RuleFile {
                    path: index.path,
                    kind: Kind::AutoMem,
                    content: index.formatted,
                    globs: None,
                    parent: None,
                });
            }
        }
    }
}

impl PromptAssembler {
    /// Fork: the memory profile of this request. None without memory, and for an incognito session without `memory`
    /// (the port is not asked then).
    pub(crate) async fn memory(&self, request: &ContextRequest) -> Option<MemoryView> {
        if self.excludes(request, IncognitoKey::Memory) {
            return None;
        }
        if let Some(roots) = &self.memory_roots {
            // Eligibility comes before the cache: a title, a hook or a subagent request of a session that has project
            // memory gets none.
            if !is_main_request(request) {
                return None;
            }
            let memory = match self.projects.get(&request.session) {
                Some(memory) => memory,
                None => {
                    let memory = roots.project(request).await?;
                    self.projects
                        .insert(request.session.clone(), memory.clone());
                    memory
                }
            };
            // An incognito profile without `systemPromptOverrides` ignores the override files.
            let overrides = !self.excludes(request, IncognitoKey::SystemPromptOverrides);
            return Some(MemoryView::Project(ProjectView::new(&memory, overrides)));
        }
        self.config.memory_dir.clone().map(MemoryView::Auto)
    }

    /// Fork: Node's `# Finishing work` and `# Memory, notes and feedback` sections: the desktop profile's main requests.
    pub(crate) fn node_tail(&self, request: &ContextRequest) -> bool {
        self.memory_roots.is_some() && is_main_request(request)
    }

    /// The session's read state takes the announced index (Node `setReadFileStateEntry` of the seeded record).
    pub(crate) fn seed_index(&self, session: &SessionId, seed: Option<IndexSeed>) {
        if let (Some(port), Some(seed)) = (&self.read_seed, seed) {
            port.seed(session, &seed.path, &seed.raw, seed.version, seed.partial);
        }
    }

    /// Fork: attach the project profile's port.
    #[must_use]
    pub fn with_memory_roots(mut self, roots: Arc<dyn MemoryRoots>) -> Self {
        self.memory_roots = Some(roots);
        self
    }

    /// Fork (slice 5): attach the table of a finished dream's one-shot reminders.
    #[must_use]
    pub fn with_memory_updates(
        mut self,
        updates: Arc<rust_cli_kernel_api::dream::MemoryUpdates>,
    ) -> Self {
        self.memory_updates = Some(updates);
        self
    }

    /// Fork: attach the read state of the tool owner, so the announced index counts as read.
    #[must_use]
    pub fn with_read_seed(mut self, seed: Arc<dyn ReadSeed>) -> Self {
        self.read_seed = Some(seed);
        self
    }
}

/// The local file port as the rule loader sees it, remembering the paths whose read or stat failed for a reason other than
/// "not there" (Node `unreadableInstructionPaths`: a `CONTEXT_SOURCE_INSTRUCTIONS_READ_FAILED` diagnostic). Only the desktop
/// profile loads through it; the TUI and `-p` read as before, where such a file is simply absent.
pub(crate) struct Recording<'a> {
    inner: &'a dyn rust_cli_kernel_api::machine::Files,
    failed: Mutex<Vec<String>>,
}

impl<'a> Recording<'a> {
    pub(crate) fn new(inner: &'a dyn rust_cli_kernel_api::machine::Files) -> Self {
        Self {
            inner,
            failed: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn failed(&self) -> Vec<String> {
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn note(&self, path: &str, error: &EnvError) {
        if !matches!(error, EnvError::NotFound { .. }) {
            let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
            if !failed.iter().any(|known| known == path) {
                failed.push(path.to_owned());
            }
        }
    }
}

#[async_trait::async_trait]
impl rust_cli_kernel_api::machine::Files for Recording<'_> {
    async fn read_file(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
        request: ReadFile,
    ) -> Result<rust_cli_kernel_api::env::FileContent, EnvError> {
        let path = request.path.as_str().to_owned();
        let found = self.inner.read_file(workspace, request).await;
        if let Err(error) = &found {
            self.note(&path, error);
        }
        found
    }

    async fn write_file(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
        context: rust_cli_kernel_api::env::OperationContext,
        request: rust_cli_kernel_api::env::WriteFile,
    ) -> Result<rust_cli_kernel_api::env::WriteReceipt, EnvError> {
        self.inner.write_file(workspace, context, request).await
    }

    async fn stat(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
        request: rust_cli_kernel_api::env_files::StatFile,
    ) -> Result<Option<rust_cli_kernel_api::env_files::FileStat>, EnvError> {
        let path = request.path.as_str().to_owned();
        let found = self.inner.stat(workspace, request).await;
        if let Err(error) = &found {
            self.note(&path, error);
        }
        found
    }

    async fn list_dir(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
        request: rust_cli_kernel_api::env_files::ListDir,
    ) -> Result<Vec<rust_cli_kernel_api::env_files::DirEntry>, EnvError> {
        self.inner.list_dir(workspace, request).await
    }
}
