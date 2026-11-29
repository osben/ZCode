//! Fork (desktop App): the Host's project memory switch per session (specs/fork-rust-project-memory.md, slice 1).
//!
//! Node reads `memoryEnabled` and `memoryIndexAsContext` once per session runtime from `session/requestRuntimePreferences`
//! and never changes them for that runtime. A fork or a side chat copies its parent's values, a subagent child reads its
//! root's. [`ProjectMemoryGates`] is the one owner of that fact, with the same shape as
//! [`ToolSearchModes`](crate::tool_search_mode::ToolSearchModes): the protocol server's Host reader fills it
//! ([`ProjectMemorySource`], the same preferences answer as the tool-search mode, so one request per root session), the
//! telemetry, the command acknowledgement and the child memory gate read it. Only the desktop app-server installs one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use async_trait::async_trait;

use crate::ids::SessionId;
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

/// The per-session table. A session with no entry is off, so a session can never get memory the Host did not turn on.
pub struct ProjectMemoryGates {
    source: Arc<dyn ProjectMemorySource>,
    roots: OnceLock<RootOf>,
    values: Mutex<HashMap<SessionId, HostMemory>>,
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

    fn table(&self) -> MutexGuard<'_, HashMap<SessionId, HostMemory>> {
        self.values.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session's values (its root's for a child); off until the Host's answer is in.
    pub fn host(&self, session: &SessionId) -> HostMemory {
        self.table()
            .get(&self.root(session))
            .copied()
            .unwrap_or_default()
    }

    /// The switch when the Host's answer is in, else None (a telemetry fact omits the field then, as Node does for a
    /// session it has no record of).
    pub fn known(&self, session: &SessionId) -> Option<bool> {
        self.table()
            .get(&self.root(session))
            .map(|value| value.enabled)
    }

    /// Reads the Host's answer for the session's root when the table has none. A failed read leaves the table as it
    /// was.
    pub async fn ensure(&self, session: &SessionId) -> Result<HostMemory, String> {
        let root = self.root(session);
        if let Some(known) = self.table().get(&root) {
            return Ok(*known);
        }
        let read = self.source.read(&root).await?;
        // A concurrent ensure may have recorded one already: the first answer stays (the value is fixed per runtime).
        Ok(*self.table().entry(root).or_insert(read))
    }

    /// A fork or a side chat copies its parent's values (Node `source.kind === "inherit"`). No-op when the parent has
    /// none: the fork then asks the Host like any new session.
    pub fn inherit(&self, parent: &SessionId, child: &SessionId) {
        let parent = self.root(parent);
        let mut table = self.table();
        if let Some(value) = table.get(&parent).copied() {
            table.insert(child.clone(), value);
        }
    }

    /// The session closed: forget its entry and the source's cached answer.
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

#[cfg(test)]
#[path = "project_memory_tests.rs"]
mod tests;
