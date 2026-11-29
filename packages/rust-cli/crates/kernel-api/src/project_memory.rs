//! Fork (desktop App): the Host's project memory switch per session (specs/fork-rust-project-memory.md, slice 1).
//!
//! Node reads `memoryEnabled` and `memoryIndexAsContext` once per session runtime from `session/requestRuntimePreferences`
//! and never changes them for that runtime. A fork or a side chat copies its parent's values, a subagent child reads its
//! root's. [`ProjectMemoryGates`] is the one owner of that fact, with the same shape as
//! [`ToolSearchModes`](crate::tool_search_mode::ToolSearchModes): the protocol server's Host reader fills it
//! ([`ProjectMemorySource`], the same preferences answer as the tool-search mode, so one request per root session), the
//! telemetry, the command acknowledgement and the child memory gate read it. Only the desktop app-server installs one.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use async_trait::async_trait;
use tokio::sync::OnceCell;

use crate::env::FileVersion;
use crate::ids::SessionId;
use crate::orchestration::ContextRequest;
use crate::tool_search_mode::RootOf;

/// What the Host's preferences answer says about memory. A Host that does not send the fields, or does not offer the
/// request at all, means both off (Node's product default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostMemory {
    /// `memoryEnabled`: the Settings master switch ("Workspace Memory").
    pub enabled: bool,
    /// `memoryIndexAsContext`: the index renders as its own background block.
    pub index_as_context: bool,
}

/// Where the Host's answer comes from.
#[async_trait]
pub trait ProjectMemorySource: Send + Sync {
    /// The values for the root session `session`. `Err` is why the read failed: the run that needed it fails, as in Node
    /// (any failure except -32601 and -32020 blocks the runtime). A Host without the feature answers `Ok(off)`.
    async fn read(&self, session: &SessionId) -> Result<HostMemory, String>;

    /// The root session closed: drop what was remembered for it.
    fn forget(&self, _session: &SessionId) {}
}

/// One session generation's snapshot: filled once, by one read that every caller of the generation shares.
type Cell = Arc<OnceCell<HostMemory>>;

/// The per-session table. A session with no entry is off, so a session can never get memory the Host did not turn on.
///
/// Each entry is one generation of a session: the cell its read fills. A close removes the entry, so a read that is still
/// pending fills an orphaned cell nobody reads (Node takes a fresh snapshot per cold materialization). A fork or a side
/// chat shares its parent's cell, so it copies the parent's value, or waits for the parent's pending read.
pub struct ProjectMemoryGates {
    source: Arc<dyn ProjectMemorySource>,
    roots: OnceLock<RootOf>,
    values: Mutex<HashMap<SessionId, Cell>>,
}

impl ProjectMemoryGates {
    pub fn new(source: Arc<dyn ProjectMemorySource>) -> Self {
        Self {
            source,
            roots: OnceLock::new(),
            values: Mutex::default(),
        }
    }

    /// Set once by the runtime with the subagent tree's root lookup.
    pub fn set_roots(&self, roots: RootOf) {
        let _ = self.roots.set(roots);
    }

    fn root(&self, session: &SessionId) -> SessionId {
        self.roots
            .get()
            .map_or_else(|| session.clone(), |roots| roots(session))
    }

    fn table(&self) -> MutexGuard<'_, HashMap<SessionId, Cell>> {
        self.values.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session's values (its root's for a child); off until the Host's answer is in.
    pub fn host(&self, session: &SessionId) -> HostMemory {
        self.table()
            .get(&self.root(session))
            .and_then(|cell| cell.get().copied())
            .unwrap_or_default()
    }

    /// The switch when the Host's answer is in, else None (a telemetry fact omits the field then, as Node does for a
    /// session it has no record of).
    pub fn known(&self, session: &SessionId) -> Option<bool> {
        self.table()
            .get(&self.root(session))
            .and_then(|cell| cell.get())
            .map(|value| value.enabled)
    }

    /// The session opens: registers its generation. Only a registered generation is filled (see [`Self::ensure`]).
    pub fn open(&self, session: &SessionId) {
        self.table().entry(session.clone()).or_default();
    }

    /// The session's generation (its root's for a child) is registered. A session that never came through the open that
    /// registers one (an internal helper session) has no project memory, and [`Self::ensure`] would refuse it.
    pub fn registered(&self, session: &SessionId) -> bool {
        self.table().contains_key(&self.root(session))
    }

    /// The session is its own root: a root session, a fork or a side chat. A subagent or workflow child answers false.
    pub fn is_root(&self, session: &SessionId) -> bool {
        self.root(session) == *session
    }

    /// Reads the Host's answer for the session's root when the generation has none; concurrent callers share the one
    /// read. A failed read leaves the cell empty, so the next call asks again. Only a registered generation is filled:
    /// a session that closed since its [`open`](Self::open) is refused, so a close can never leave an entry behind for a
    /// later reopen to reuse without a read.
    pub async fn ensure(&self, session: &SessionId) -> Result<HostMemory, String> {
        let root = self.root(session);
        let cell = self
            .table()
            .get(&root)
            .cloned()
            .ok_or_else(|| format!("the session {root} is not open"))?;
        cell.get_or_try_init(|| self.source.read(&root))
            .await
            .copied()
    }

    /// A fork or a side chat copies its parent's values (Node `source.kind === "inherit"`) by sharing the parent's cell.
    /// A parent that has not read yet still shares its pending read, so the fork never reads the Host on its own. A parent
    /// that is not open (closed, or never opened here) gives nothing and gets no entry made for it.
    pub fn inherit(&self, parent: &SessionId, child: &SessionId) {
        let parent = self.root(parent);
        let mut table = self.table();
        if let Some(cell) = table.get(&parent).cloned() {
            table.insert(child.clone(), cell);
        }
    }

    /// The session closed: forget its generation and the source's cached answer.
    pub fn forget(&self, session: &SessionId) {
        self.table().remove(session);
        self.source.forget(session);
    }
}

/// The inputs of one session's project memory gate. Node combines them in two steps: the runtime config's
/// `memory.enabled` (the Host switch writes `false` only when off, so an on switch leaves `features.memory` in charge;
/// an incognito profile without `memory` forces `false`), then `resolveEnabledProjectMemoryRoot` (`enabled`, `use` not
/// `false`, a storage root, a main-equivalent task type). A remote primary environment has no project memory
/// (specs/fork-rust-project-memory.md section 7).
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryGate {
    /// The session's frozen Host switch.
    pub host: bool,
    /// `features.memory`.
    pub feature: bool,
    /// `memory.use`.
    pub use_memory: bool,
    /// The incognito profile keeps `memory` (true without a profile).
    pub incognito_keeps_memory: bool,
    /// A root session, a fork, a selection side chat or the session that launched a workflow.
    pub main_equivalent: bool,
    pub has_storage_root: bool,
    /// The primary environment is local.
    pub local_primary: bool,
}

impl MemoryGate {
    /// Node's `config.memory.enabled`.
    pub fn enabled(&self) -> bool {
        self.host && self.feature && self.incognito_keeps_memory
    }

    /// The session has a project memory root.
    pub fn is_open(&self) -> bool {
        self.enabled()
            && self.use_memory
            && self.has_storage_root
            && self.main_equivalent
            && self.local_primary
    }
}

/// Fork (slice 2): a session's project memory, resolved once from the gate when the session first needs it. Node
/// freezes all of it at runtime creation, so it does not change while the session lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMemory {
    /// `<cli storage>/memories/projects/<slug>-<hash16>/memory`, without a trailing separator.
    pub root: PathBuf,
    /// The Host's `memoryIndexAsContext`.
    pub index_as_context: bool,
    /// The `memory-guidance` override (trimmed, never empty); None keeps the built-in text.
    pub guidance: Option<String>,
}

/// Fork (slice 2): the port of the project profile. The context assembler asks it per request; None means the session has
/// no project memory (gate closed, or a request that is not a main-equivalent one). The assembler itself drops the answer
/// for an incognito session without `memory`.
#[async_trait]
pub trait MemoryRoots: Send + Sync {
    async fn project(&self, request: &ContextRequest) -> Option<ProjectMemory>;
}

/// Fork (slice 2): Node's `seededFromContext` read state record of the announced index (`runtime/methods/context.ts`
/// `readProjectMemoryIndex`): the index counts as read, with the file's version, so a Write or Edit of it needs no Read first.
/// `partial` is Node's `isPartialView`: the announced text differs from the file.
pub trait ReadSeed: Send + Sync {
    fn seed(
        &self,
        session: &SessionId,
        path: &str,
        content: &str,
        version: FileVersion,
        partial: bool,
    );
}

#[cfg(test)]
#[path = "project_memory_tests.rs"]
mod tests;
