//! Fork (desktop App): the memory directory a session's Write and Edit may use (specs/fork-rust-project-memory.md, slice 3).
//!
//! Node's tool executor reads one `getMemoryRoot` per runtime: the project memory root of a main-equivalent session, or the
//! agent's own root for a custom agent with a `memory` scope. The permission rule (`memory.file.markdown`) and the
//! `originSessionId` stamp both read it. [`MemoryFileRoots`] is that lookup. [`MemoryFileRootTable`] answers it: a child run
//! registers its own root for the length of the run, and any other session asks the table's fallback (the app-server's project
//! memory gate), so a session that has neither has no root and the rule and the stamp stay off.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use async_trait::async_trait;

use crate::ids::SessionId;

/// Read side: the memory directory the session's own tool calls may write Markdown into, if any. A subagent child without
/// a memory scope of its own gets none: it never inherits its parent's project root.
#[async_trait]
pub trait MemoryFileRoots: Send + Sync {
    async fn root(&self, session: &SessionId) -> Option<String>;
}

/// The per-session table behind [`MemoryFileRoots`].
#[derive(Default)]
pub struct MemoryFileRootTable {
    roots: Mutex<HashMap<SessionId, PathBuf>>,
    /// Asked for a session with no entry of its own: the app-server's project memory root, which the gate resolves from the
    /// session's live facts, so there is no second registry of sessions to keep in step.
    fallback: Option<Arc<dyn MemoryFileRoots>>,
    /// Set once by the runtime: true for a session whose incognito profile does not keep `memory` (Node's `memory.enabled`
    /// is then false). Such a session has no root, whoever registered one.
    excluded: OnceLock<Excluded>,
}

/// The incognito check of a session.
pub type Excluded = Arc<dyn Fn(&SessionId) -> bool + Send + Sync>;

impl MemoryFileRootTable {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_fallback(mut self, fallback: Arc<dyn MemoryFileRoots>) -> Self {
        self.fallback = Some(fallback);
        self
    }

    /// The runtime's incognito check; set once.
    pub fn set_excluded(&self, excluded: Excluded) {
        let _ = self.excluded.set(excluded);
    }

    /// `session` writes memory files under `root` from now on.
    pub fn set(&self, session: &SessionId, root: PathBuf) {
        self.table().insert(session.clone(), root);
    }

    /// The session (or the child run) ended: its root is gone.
    pub fn forget(&self, session: &SessionId) {
        self.table().remove(session);
    }

    pub fn get(&self, session: &SessionId) -> Option<PathBuf> {
        self.table().get(session).cloned()
    }

    fn table(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, PathBuf>> {
        self.roots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl MemoryFileRoots for MemoryFileRootTable {
    async fn root(&self, session: &SessionId) -> Option<String> {
        if self
            .excluded
            .get()
            .is_some_and(|excluded| excluded(session))
        {
            return None;
        }
        if let Some(root) = self.get(session) {
            return Some(root.to_string_lossy().into_owned());
        }
        self.fallback.as_ref()?.root(session).await
    }
}

#[cfg(test)]
#[path = "memory_files_tests.rs"]
mod tests;
