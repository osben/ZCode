//! Fork (desktop App): the memory directory a session's Write and Edit may use (specs/fork-rust-project-memory.md, slice 3).
//!
//! Node's tool executor reads one `getMemoryRoot` per runtime: the project memory root of a main-equivalent session, or the
//! agent's own root for a custom agent with a `memory` scope. The permission rule (`memory.file.markdown`) and the
//! `originSessionId` stamp both read it. [`MemoryFileRoots`] is that lookup. [`MemoryFileRootTable`] is its one writable
//! owner: whoever resolves a session's root registers it when the session (or the child run) starts and forgets it when it
//! ends, so a session that never registered has no root and the rule and the stamp stay off.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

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
}

impl MemoryFileRootTable {
    pub fn new() -> Self {
        Self::default()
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
        self.get(session)
            .map(|root| root.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
#[path = "memory_files_tests.rs"]
mod tests;
