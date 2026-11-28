//! Fork (specs/fork-rust-tool-search-mode.md): the per-session tool-search gate. Under the desktop app-server the Host's
//! `toolSearchMode` decides, per session, whether `ToolSearch` and its `DeferredToolCall` wrapper exist for it. A session the
//! Host did not turn the mode on for (or whose answer is not in yet) has neither, so its first request carries every tool
//! inline, as Node's `off` does.

use std::sync::Arc;

use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::mcp_state::McpConnections;
use rust_cli_kernel_api::orchestration::{ToolRegistry, ToolSnapshot};
use rust_cli_kernel_api::tool::Tool;
use rust_cli_kernel_api::tool_names::{DEFERRED_TOOL_CALL, TOOL_SEARCH};
use rust_cli_kernel_api::tool_search_mode::ToolSearchModes;
use rust_cli_prompts::models::HostToolSearchMode;

/// The base registry with the tool-search tools gated by the session's Host mode.
pub struct SearchGated {
    base: Arc<dyn ToolRegistry>,
    modes: Arc<ToolSearchModes>,
}

impl SearchGated {
    pub fn new(base: Arc<dyn ToolRegistry>, modes: Arc<ToolSearchModes>) -> Self {
        Self { base, modes }
    }

    /// Whether the session's mode removes the tool-search tools. The model's tool-call support is not known here; a model
    /// without it is handled per request (`HostToolSearchMode::setting`).
    fn closed(&self, session: &SessionId) -> bool {
        self.modes.mode(session) == HostToolSearchMode::Off
    }

    fn is_search(name: &str) -> bool {
        name == TOOL_SEARCH || name == DEFERRED_TOOL_CALL
    }
}

impl ToolRegistry for SearchGated {
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.base.tools()
    }

    fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.base.find(name)
    }

    fn find_for(&self, session: &SessionId, name: &str) -> Option<Arc<dyn Tool>> {
        if Self::is_search(name) && self.closed(session) {
            return None;
        }
        self.base.find_for(session, name)
    }

    fn withheld(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.base.withheld(name)
    }

    fn hides(&self, name: &str) -> bool {
        self.base.hides(name)
    }

    fn keeps_order(&self) -> bool {
        self.base.keeps_order()
    }

    fn snapshot(&self, session: &SessionId) -> ToolSnapshot {
        let mut snapshot = self.base.snapshot(session);
        if self.closed(session) {
            snapshot.tools.retain(|tool| !Self::is_search(tool.name()));
        }
        snapshot
    }

    fn mcp(&self) -> Option<Arc<dyn McpConnections>> {
        self.base.mcp()
    }

    fn mcp_for(&self, session: &SessionId) -> Option<Arc<dyn McpConnections>> {
        self.base.mcp_for(session)
    }
}
