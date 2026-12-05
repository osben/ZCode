//! Fork (F3, specs/fork-rust-node-helper.md "Lazy start"): helper-hosted servers stay pending until a session's first
//! tool snapshot or an MCP status listing asks for them, so an app-server with Office plugins does not start the
//! helper at boot.

use std::sync::Arc;

use rust_cli_base::TaskScope;
use rust_cli_kernel_api::manage::McpServerState;
use rust_cli_kernel_api::mcp::McpTransportConfig;
use serde_json::json;

use super::*;
use crate::mcp::McpScope;
use crate::test_support::{FakeMcp, server, workspace};

fn helper_config(name: &str) -> McpServer {
    McpServer {
        name: name.to_owned(),
        scope: McpScope::Plugin,
        transport: McpTransportConfig::NodeHelper,
        options: Default::default(),
        oauth: None,
        machine: Default::default(),
    }
}

fn stdio_config(name: &str) -> McpServer {
    McpServer {
        transport: McpTransportConfig::stdio("node".to_owned(), Vec::new()),
        scope: McpScope::Project,
        ..helper_config(name)
    }
}

fn tools_server() -> Arc<crate::test_support::Handler> {
    server(json!({"tools": {}}), None, |method, _| match method {
        "tools/list" => Some(Ok(
            json!({"tools": [{"name": "make", "inputSchema": {"type": "object"}}]}),
        )),
        _ => None,
    })
}

fn rig() -> (Arc<FakeMcp>, TaskScope, McpManager) {
    let fake = Arc::new(
        FakeMcp::default()
            .with("plugin:docs:office", tools_server())
            .with("files", tools_server()),
    );
    let scope = TaskScope::root("test", |_| {});
    let manager = McpManager::new(
        fake.clone(),
        scope.spawner(),
        McpSettings::default(),
        crate::clock_tests::clock(),
    );
    manager.start(
        workspace(),
        vec![helper_config("plugin:docs:office"), stdio_config("files")],
    );
    (fake, scope, manager)
}

fn connected_servers(fake: &FakeMcp) -> Vec<String> {
    let mut names: Vec<String> = fake.roots().into_iter().map(|(name, _)| name).collect();
    names.sort();
    names.dedup();
    names
}

async fn settle(manager: &McpManager, name: &str) {
    let mut changes = manager.0.changed.subscribe();
    while manager
        .status()
        .iter()
        .any(|(server, status)| server == name && status.pending())
    {
        changes.changed().await.unwrap();
    }
}

#[tokio::test]
async fn a_helper_hosted_server_waits_for_the_first_tool_snapshot() {
    let (fake, _scope, manager) = rig();
    settle(&manager, "files").await;
    tokio::task::yield_now().await;
    assert_eq!(connected_servers(&fake), ["files"]);
    assert!(manager.has_pending(), "the helper-hosted server is pending");

    let (_, view) = manager.snapshot();
    assert!(
        view.pending()
            .iter()
            .any(|name| name == "plugin:docs:office"),
        "the snapshot that wakes it still shows it connecting"
    );
    settle(&manager, "plugin:docs:office").await;
    assert_eq!(connected_servers(&fake), ["files", "plugin:docs:office"]);
    assert!(manager.find("mcp__plugin_docs_office__make").is_some());

    // Woken once: later snapshots do not reconnect.
    manager.snapshot();
    manager.snapshot_where(|_| true);
    tokio::task::yield_now().await;
    assert_eq!(fake.roots().len(), 2);
}

#[tokio::test]
async fn an_mcp_status_listing_wakes_helper_hosted_servers() {
    let (fake, _scope, manager) = rig();
    let office = manager
        .server_infos()
        .into_iter()
        .find(|info| info.name == "plugin:docs:office")
        .unwrap();
    assert_eq!(office.state, McpServerState::Pending);
    settle(&manager, "plugin:docs:office").await;
    assert!(connected_servers(&fake).contains(&"plugin:docs:office".to_owned()));
}

#[tokio::test]
async fn an_incognito_snapshot_wakes_them_too() {
    let (fake, _scope, manager) = rig();
    manager.snapshot_where(|scope| scope != McpScope::Plugin);
    settle(&manager, "plugin:docs:office").await;
    assert!(connected_servers(&fake).contains(&"plugin:docs:office".to_owned()));
}

#[tokio::test]
async fn a_server_disabled_before_it_wakes_stays_disabled() {
    let (fake, _scope, manager) = rig();
    manager
        .control(
            rust_cli_kernel_api::manage::McpAction::Disable,
            &["plugin:docs:office".to_owned()],
        )
        .await;
    manager.snapshot();
    tokio::task::yield_now().await;
    assert!(!connected_servers(&fake).contains(&"plugin:docs:office".to_owned()));
    assert!(
        manager
            .status()
            .iter()
            .any(|(name, status)| name == "plugin:docs:office" && *status == McpStatus::Disabled)
    );
}

/// A wake that finds no workspace yet keeps the deferred flag, so the next wake still starts the servers.
#[tokio::test]
async fn a_wake_before_the_workspace_is_known_keeps_the_deferred_flag() {
    use std::sync::atomic::Ordering;
    let (fake, _scope, manager) = rig();
    settle(&manager, "files").await;
    let known = manager.0.workspace.lock_unpoisoned().take();
    manager.0.wake_deferred();
    tokio::task::yield_now().await;
    assert!(manager.0.deferred.load(Ordering::Acquire));
    assert_eq!(connected_servers(&fake), ["files"]);

    *manager.0.workspace.lock_unpoisoned() = known;
    manager.0.wake_deferred();
    settle(&manager, "plugin:docs:office").await;
    assert_eq!(connected_servers(&fake), ["files", "plugin:docs:office"]);
}

/// Fork (specs/fork-rust-desktop-lazy-mcp.md): the desktop app-server's process set connects on the first snapshot.
fn lazy_rig() -> (Arc<FakeMcp>, TaskScope, McpManager) {
    let fake = Arc::new(FakeMcp::default().with("files", tools_server()));
    let scope = TaskScope::root("test", |_| {});
    let manager = McpManager::new(
        fake.clone(),
        scope.spawner(),
        McpSettings::default(),
        crate::clock_tests::clock(),
    );
    manager.set_lazy_start();
    manager.start(workspace(), vec![stdio_config("files")]);
    (fake, scope, manager)
}

#[tokio::test]
async fn a_lazy_manager_connects_a_stdio_server_only_on_the_first_snapshot() {
    let (fake, _scope, manager) = lazy_rig();
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert!(
        connected_servers(&fake).is_empty(),
        "nothing spawns at start"
    );
    assert!(manager.has_pending());

    manager.snapshot();
    settle(&manager, "files").await;
    assert_eq!(connected_servers(&fake), ["files"]);
    assert!(manager.find("mcp__files__make").is_some());

    manager.snapshot();
    tokio::task::yield_now().await;
    assert_eq!(fake.roots().len(), 1, "woken once");
}

#[tokio::test]
async fn a_status_listing_wakes_a_lazy_manager() {
    let (fake, _scope, manager) = lazy_rig();
    manager.server_infos();
    settle(&manager, "files").await;
    assert_eq!(connected_servers(&fake), ["files"]);
}

/// An MCP App reopened before the session's first turn waits for its server's connection: the wait wakes it.
#[tokio::test]
async fn waiting_for_a_server_wakes_a_lazy_manager() {
    let (fake, _scope, manager) = lazy_rig();
    let cancel = tokio_util::sync::CancellationToken::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        manager.wait_server_settled("files", &cancel),
    )
    .await
    .expect("the wait ends when the woken server connects");
    assert_eq!(connected_servers(&fake), ["files"]);
}

/// A reload that changes a server of a lazy manager defers its reconnect too, until the next wake.
#[tokio::test]
async fn a_changed_server_of_a_lazy_manager_reconnects_on_the_next_wake() {
    let (fake, _scope, manager) = lazy_rig();
    manager.snapshot();
    settle(&manager, "files").await;
    assert_eq!(fake.roots().len(), 1);

    let changed = McpServer {
        transport: McpTransportConfig::stdio("node".to_owned(), vec!["--v2".to_owned()]),
        ..stdio_config("files")
    };
    let _ = manager.reconcile(workspace(), vec![changed]);
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fake.roots().len(), 1, "the reload spawns nothing");
    assert!(manager.has_pending());

    manager.snapshot();
    settle(&manager, "files").await;
    assert_eq!(fake.roots().len(), 2);
}
