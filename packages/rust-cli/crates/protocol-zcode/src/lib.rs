//! App 协议的前端（docs/specs/rust-cli/app-protocol.md §3.4）：Host 经 stdio 驱动的 V4 方法、命令、三种主题与 Host
//! 还在调用的旧方法。与 tui、headless 同层：只经内核的会话 API 与平台层，协议的机制在 protocol-core。
//!
//! 入口（cli 的 `app-server --stdio`）的顺序：[`connection::start`](rust_cli_protocol_core::connection::start) 起写者，
//! [`Context::new`]；[`connection::serve`](rust_cli_protocol_core::connection::serve) 配 [`connection::Deferred`] 在组装
//! 之前就开始读 Host 的输入（自己请求的回复要在组装期间送达，例如凭据加解密）；马上 [`Startup::checking`]（Host 要求 30 s
//! 内有首帧）；用 [`HostHeaders`] 与 [`HostCredentialCipher`] 组装平台层与内核；[`Startup::ready`] 或 [`Startup::failed`]；
//! 内核装好后 [`handler`] 交给 `Deferred` 的安装端，之后 Host 的请求才被处理。Host 关掉输入时读者结束。
//! （specs/fork-rust-credential-cipher.md，「Startup ordering」）

mod attach;
mod attachment_share;
mod attachment_text;
mod attachments;
mod automation_port;
mod child_runs;
mod cipher;
mod commands;
pub mod context;
mod context_composition;
mod fork;
pub mod headers;
mod host_memory;
mod ids;
mod inbound;
mod inbox;
mod index;
mod legacy;
mod lifecycle;
mod live;
mod network_capture;
mod off_peak_control;
mod off_peak_lifecycle;
mod off_peak_port;
mod off_peak_ticket;
mod preparation;
mod presence_gate;
mod projection;
mod reservations;
// Fork: specs/fork-rust-reply-language.md.
mod reply_language;
mod server;
mod session_debug;
mod subagent_config;
mod subscribe;
mod telemetry;
// Fork: specs/fork-rust-topic-resource.md.
mod topic_resource;
mod uploads;
mod wire;
mod worktree;

use std::sync::Arc;

use rust_cli_base::Spawner;
use rust_cli_kernel_api::session_api::Kernel;
use rust_cli_protocol_core::connection;
use serde_json::json;

pub use attach::{HOST_ATTACH_ACK_ENV, serve_attached};
pub use automation_port::HostAutomations;
pub use cipher::HostCredentialCipher;
pub use context::Context;
pub use fork::hook_review::codes as hook_review_codes;
// Fork (F7 PR 3): the app-provided tools router of the panels of Rust-run servers (specs/fork-rust-node-helper.md).
pub use fork::mcp_ui_app_tools::AppToolRouter;
pub use fork::node_helper::{
    HelperCatalog, HelperRoutedMcp, NODE_HELPER_UNAVAILABLE, NodeHelper, NodeHelperLauncher,
    NodeHelperProcess, Timing as NodeHelperTiming,
};
// Fork: the workflow engine's helper client, sandbox child and NDJSON host (specs/fork-rust-workflow-engine.md, 4.1).
pub use fork::workflow_child::{
    ChildCommand, ChildLauncher, ChildStreams, Invocation, LaunchedChild, MAX_OLD_SPACE_MB,
    invocation as child_invocation,
};
pub use fork::workflow_compile::{self, CompileRequest, Compiled};
pub use fork::workflow_entry::{EntryFile, EntryLocation, write_entry};
pub use fork::workflow_host::{
    ChildHandler, ChildIo, Outcome, StopReason, run as run_workflow_child,
};
// Fork (W7-5a-1): the child runner port's implementation over the helper client, the entry writer and the host.
pub use fork::workflow_progress::{
    BridgeDelivery, SignalNotices, WorkflowNotices, WorkflowProgressHost,
};
pub use fork::workflow_reminder::{
    BlockedReminderClock, OpenDecisions, OpenHole, OpenQuestion, REMINDER_DELAYS_MS, Reminder,
    ReminderHost,
};
pub use fork::workflow_reminder_host::{
    ReminderTimers, RunDecisions, RunDecisionsSource, SessionReminders, TokioTimers,
    WorkflowReminders, open_decisions_of,
};
pub use fork::workflow_runner::ProtocolChildRunner;
// Fork (W7-11, 9.44): the snippet runner the composition builds the snippet service over.
pub use fork::workflow_snippet::ProtocolSnippetRunner;
pub use fork::workflow_wire::{ChildEvent, ChildRequest, Completion, CreateActor, WireError};
pub use fork::{
    Admission, ReviewBundle, ReviewItem, ReviewLookup, ReviewSource, StoredTrust, ToggleError,
    WorkspaceAdmin, WorkspaceTarget,
};
pub use headers::HostHeaders;
pub use network_capture::{NetworkCapture, with_network_capture};
pub use off_peak_port::HostOffPeak;
pub use reply_language::HostReplyLanguage;
pub use server::Defaults;
pub use subagent_config::{
    HostPreferences, HostProjectMemorySource, HostSubagentConfig, HostToolSearchSource,
};
pub use topic_resource::HostTopicResources;

/// 存储的启动状态（`startup/storageState`，`zcodeStorageStartupStateSchema`）：checking → ready / failed。迁移与备份只由
/// Node 的存储准备 Worker 做，这里只报本进程打开会话库的结果。
pub struct Startup {
    context: Arc<Context>,
    attempt: String,
    database: String,
    sequence: std::sync::atomic::AtomicU64,
    started: u64,
}

pub const STORAGE_STATE: &str = "startup/storageState";

impl Startup {
    /// `database` 是不带路径与凭据的不透明 ID（同一个进程里不变）。
    pub fn new(context: Arc<Context>, database: impl Into<String>) -> Self {
        Self {
            attempt: context.fresh("attempt"),
            started: context.now(),
            context,
            database: database.into(),
            sequence: std::sync::atomic::AtomicU64::new(0),
        }
    }

    async fn send(&self, phase: &str, error: Option<&str>) {
        let sequence = self
            .sequence
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let mut state = json!({
            "schemaVersion": 1,
            "attemptId": self.attempt,
            "sequence": sequence,
            "databaseId": self.database,
            "databaseKind": "session",
            "phase": phase,
            "elapsedMs": self.context.now().saturating_sub(self.started),
        });
        if let Some(code) = error {
            state["errorCode"] = json!(code);
        }
        self.context.peer.notify(STORAGE_STATE, &state).await;
    }

    pub async fn checking(&self) {
        self.send("checking", None).await;
    }

    pub async fn ready(&self) {
        self.send("ready", None).await;
    }

    /// `code` 是 `databaseStartupErrorCodeSchema` 的值（例如 `open_failed`、`unsupported_runtime`）。
    pub async fn failed(&self, code: &str) {
        self.send("failed", Some(code)).await;
    }
}

/// 协议的处理方（不读输入）：启动时可以先开读者（[`connection::Deferred`]），内核装好后再交给它。
pub fn handler(
    context: Arc<Context>,
    kernel: Arc<dyn Kernel>,
    defaults: Defaults,
    spawner: Spawner,
) -> Arc<dyn connection::Service> {
    crate::context_composition::forward(context.peer.clone(), kernel.as_ref(), &spawner);
    let server = Arc::new(server::Server::new(
        context,
        kernel,
        spawner.clone(),
        defaults,
    ));
    // Fork: idle sessions are unloaded as Node's resident pool does (specs/fork-rust-session-resident-pool.md).
    fork::resident_pool::start(&server, &spawner);
    // Fork (F7 PR 1): the panel owner of the Rust-run servers delivers its pluginUi deltas through this server.
    let answers: std::sync::Weak<dyn fork::node_helper::HelperRequests> =
        Arc::downgrade(&server) as _;
    let ui = fork::mcp_ui_rust::RustMcpUi::new(answers.clone());
    // Fork (F7 PR 3): the router's Rust side is bound by the context, whichever of the two is installed last.
    server.context.set_mcp_ui(ui);
    // Fork: the Node helper's requests are answered by this server (specs/fork-rust-node-helper.md F3).
    if let Some(helper) = server.context.node_helper() {
        helper.set_requests(answers);
    }
    Arc::new(server::Handler(server))
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
