//! Fork (desktop App): the Host's `toolSearchMode` per session (specs/fork-rust-tool-search-mode.md).
//!
//! Node reads the setting once per session runtime from `session/requestRuntimePreferences` and never changes it for that
//! runtime. A fork or a child copies its parent's value. [`ToolSearchModes`] is the one owner of that fact: the protocol
//! server's Host reader fills it ([`ToolSearchModeSource`]), the registry gate, the request builder, the context listings
//! and the usage analyzer read it. Only the desktop app-server installs one; the TUI and `-p` keep the process setting
//! (`ENABLE_TOOL_SEARCH`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use rust_cli_prompts::models::HostToolSearchMode;

use crate::ids::SessionId;

/// The subagent tree's root of a session (children read the root's mode).
pub type RootOf = Arc<dyn Fn(&SessionId) -> SessionId + Send + Sync>;

/// Where the Host's answer comes from.
#[async_trait]
pub trait ToolSearchModeSource: Send + Sync {
    /// The mode for the root session `session`. `Err` is why the read failed: the run that needed it fails, as in Node
    /// (any failure except -32601 and -32020 blocks the runtime). A Host without the feature answers `Ok(Off)`.
    async fn read(&self, session: &SessionId) -> Result<HostToolSearchMode, String>;

    /// The root session closed: drop what was remembered for it.
    fn forget(&self, _session: &SessionId) {}
}

/// The per-session table. A session with no entry is off (Node's default), so a session can never ask for tools the Host
/// did not turn on.
pub struct ToolSearchModes {
    source: Arc<dyn ToolSearchModeSource>,
    roots: OnceLock<RootOf>,
    modes: Mutex<HashMap<SessionId, HostToolSearchMode>>,
}

impl ToolSearchModes {
    pub fn new(source: Arc<dyn ToolSearchModeSource>) -> Self {
        Self {
            source,
            roots: OnceLock::new(),
            modes: Mutex::default(),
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

    fn table(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, HostToolSearchMode>> {
        self.modes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The session's mode (its root's for a child); off until the Host's answer is in.
    pub fn mode(&self, session: &SessionId) -> HostToolSearchMode {
        self.table()
            .get(&self.root(session))
            .copied()
            .unwrap_or_default()
    }

    /// Reads the Host's answer for the session's root when the table has none. Called before a run's first request, so a
    /// request never runs without the snapshot. A failed read leaves the table as it was and fails the run.
    pub async fn ensure(&self, session: &SessionId) -> Result<HostToolSearchMode, String> {
        let root = self.root(session);
        if let Some(known) = self.table().get(&root) {
            return Ok(*known);
        }
        let read = self.source.read(&root).await?;
        // A concurrent ensure may have recorded one already: the first answer stays (the mode is fixed per runtime).
        Ok(*self.table().entry(root).or_insert(read))
    }

    /// A fork copies its parent's mode (Node `source.kind === "inherit"`). No-op when the parent has none: the fork then
    /// asks the Host like any new session.
    pub fn inherit(&self, parent: &SessionId, child: &SessionId) {
        let parent = self.root(parent);
        let mut table = self.table();
        if let Some(mode) = table.get(&parent).copied() {
            table.insert(child.clone(), mode);
        }
    }

    /// Records a mode without asking the Host (tests and a session whose answer arrived with its open).
    pub fn record(&self, session: &SessionId, mode: HostToolSearchMode) {
        self.table().insert(session.clone(), mode);
    }

    /// The session closed: forget its entry and the source's cached answer.
    pub fn forget(&self, session: &SessionId) {
        self.table().remove(session);
        self.source.forget(session);
    }
}

#[cfg(test)]
#[path = "tool_search_mode_tests.rs"]
mod tests;
