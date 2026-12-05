//! `isolation` of a Node server config (`specs/fork-rust-mcp-isolation.md`): which sessions share a connection.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rust_cli_base::TaskScope;
use rust_cli_kernel_api::workspace_key::SessionWorkspaces;
use serde_json::json;

use super::*;
use crate::mcp::{McpIsolation, McpScope, McpServerOptions};
use crate::test_support::{FakeMcp, server, workspace};
use rust_cli_kernel_api::env::EnvPath;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::mcp::McpTransportConfig;

fn config(name: &str, isolation: McpIsolation) -> McpServer {
    McpServer {
        name: name.to_owned(),
        scope: McpScope::Project,
        transport: McpTransportConfig::stdio("node".to_owned(), Vec::new()),
        options: McpServerOptions {
            isolation,
            ..Default::default()
        },
        oauth: None,
        machine: Default::default(),
    }
}

fn tool_list(count: usize) -> serde_json::Value {
    let tools: Vec<_> = (0..count)
        .map(|n| json!({"name": format!("t{n}"), "inputSchema": {"type": "object"}}))
        .collect();
    json!({ "tools": tools })
}

fn fake_with(count: Arc<AtomicUsize>) -> Arc<FakeMcp> {
    Arc::new(FakeMcp::default().with(
        "srv",
        server(json!({"tools": {}}), None, move |method, _| match method {
            "tools/list" => Some(Ok(tool_list(count.load(Ordering::SeqCst)))),
            _ => None,
        }),
    ))
}

fn fake() -> Arc<FakeMcp> {
    fake_with(Arc::new(AtomicUsize::new(1)))
}

fn groups(fake: &Arc<FakeMcp>, scope: &TaskScope) -> WorkspaceMcp {
    let process = Arc::new(McpManager::new(
        fake.clone(),
        scope.spawner(),
        McpSettings::default(),
        crate::clock_tests::clock(),
    ));
    WorkspaceMcp::new(
        fake.clone(),
        scope.spawner(),
        McpSettings::default(),
        crate::clock_tests::clock(),
        None,
        process,
    )
}

fn session_in(sessions: &SessionWorkspaces, id: &str, root: &str) -> SessionId {
    let session = SessionId::new(id);
    sessions.record(
        &session,
        WorkspaceRef {
            root: EnvPath::new(root),
            ..workspace()
        },
    );
    session
}

fn connects(fake: &FakeMcp) -> usize {
    fake.roots()
        .iter()
        .filter(|(server, _)| server == "srv")
        .count()
}

async fn open(
    mcp: &WorkspaceMcp,
    sessions: &SessionWorkspaces,
    id: &str,
    root: &str,
) -> Arc<McpManager> {
    let session = session_in(sessions, id, root);
    let manager = mcp.for_session(sessions, &session);
    manager.wait_ready().await;
    manager
}

fn tools(manager: &McpManager) -> usize {
    manager.server_infos().iter().map(|info| info.tools).sum()
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..300 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The process root's own manager joins the workspace hub (specs/fork-rust-helper-plugins-live.md): after a root slot
/// installs, a root session's forked manager joins the connection the process manager opened instead of adding a
/// second one.
#[tokio::test]
async fn the_process_root_shares_a_workspace_isolated_connection_with_its_sessions() {
    let scope = TaskScope::root("test", |_| {});
    let fake = fake();
    let mcp = groups(&fake, &scope);
    mcp.set_process_key("/work/a".to_owned());
    let servers = vec![config("srv", McpIsolation::Workspace)];
    mcp.process().start(workspace(), servers.clone());
    mcp.process().wait_ready().await;
    mcp.start("/work/a", workspace(), servers);
    let sessions = SessionWorkspaces::default();

    open(&mcp, &sessions, "a", "/work/a").await;

    assert_eq!(connects(&fake), 1, "one connection for the workspace");
}

fn started(isolation: McpIsolation) -> (Arc<FakeMcp>, WorkspaceMcp, SessionWorkspaces, TaskScope) {
    let scope = TaskScope::root("test", |_| {});
    let fake = fake();
    let mcp = groups(&fake, &scope);
    mcp.start("/work/a", workspace(), vec![config("srv", isolation)]);
    (fake, mcp, SessionWorkspaces::default(), scope)
}

#[tokio::test]
async fn closing_a_session_closes_its_own_connection() {
    let (fake, mcp, sessions, _scope) = started(McpIsolation::Session);
    let a = session_in(&sessions, "a", "/work/a");
    open(&mcp, &sessions, "a", "/work/a").await;
    open(&mcp, &sessions, "b", "/work/a").await;

    mcp.release(&a);
    until(|| fake.closed().len() == 1).await;

    assert_eq!(fake.closed(), ["srv"], "only a's process is closed");
}

#[tokio::test]
async fn a_handshake_in_flight_when_its_session_closes_is_closed() {
    let scope = TaskScope::root("test", |_| {});
    let fake = Arc::new(FakeMcp::default().with("srv", crate::test_support::held(|_, _| None)));
    let mcp = groups(&fake, &scope);
    let sessions = SessionWorkspaces::default();
    mcp.start(
        "/work/a",
        workspace(),
        vec![config("srv", McpIsolation::Session)],
    );
    let a = session_in(&sessions, "a", "/work/a");
    mcp.for_session(&sessions, &a);
    until(|| connects(&fake) == 1).await;
    settle().await;

    mcp.release(&a);
    until(|| fake.closed().len() == 1).await;

    assert_eq!(
        fake.closed(),
        ["srv"],
        "the unfinished connection is closed"
    );
}

fn subscribing_fake() -> Arc<FakeMcp> {
    Arc::new(FakeMcp::default().with(
        "srv",
        server(
            json!({"tools": {}, "resources": {"subscribe": true}}),
            None,
            |method, _| match method {
                "tools/list" => Some(Ok(tool_list(1))),
                "resources/subscribe" | "resources/unsubscribe" => Some(Ok(json!({}))),
                _ => None,
            },
        ),
    ))
}

fn sent(fake: &FakeMcp, method: &str) -> usize {
    fake.received()
        .iter()
        .filter(|(_, message)| message["method"] == method)
        .count()
}

#[tokio::test]
async fn one_sessions_unsubscribe_keeps_the_shared_subscription_for_the_other() {
    let scope = TaskScope::root("test", |_| {});
    let fake = subscribing_fake();
    let mcp = groups(&fake, &scope);
    let sessions = SessionWorkspaces::default();
    mcp.start(
        "/work/a",
        workspace(),
        vec![config("srv", McpIsolation::Workspace)],
    );
    let a = open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;
    let never = tokio_util::sync::CancellationToken::new();
    for (manager, who) in [(&a, "a|x|1"), (&b, "b|x|1")] {
        let connection = manager.app_connection("srv").expect("connected");
        manager
            .app_subscribe("srv", &connection, "file:///r", who, &never)
            .await
            .expect("subscribed");
    }
    assert_eq!(
        sent(&fake, "resources/subscribe"),
        1,
        "one wire subscription"
    );

    a.app_unsubscribe("srv", "file:///r", "a|x|1").await;
    settle().await;
    assert_eq!(sent(&fake, "resources/unsubscribe"), 0, "b still holds it");

    b.app_unsubscribe("srv", "file:///r", "b|x|1").await;
    until(|| sent(&fake, "resources/unsubscribe") == 1).await;
    assert_eq!(sent(&fake, "resources/unsubscribe"), 1);
}

#[tokio::test]
async fn a_leaving_sessions_only_subscription_is_unsubscribed_on_the_surviving_connection() {
    let scope = TaskScope::root("test", |_| {});
    let fake = subscribing_fake();
    let mcp = groups(&fake, &scope);
    let sessions = SessionWorkspaces::default();
    mcp.start(
        "/work/a",
        workspace(),
        vec![config("srv", McpIsolation::Workspace)],
    );
    let a = session_in(&sessions, "a", "/work/a");
    let manager_a = open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;
    let never = tokio_util::sync::CancellationToken::new();
    let connection = manager_a.app_connection("srv").expect("connected");
    manager_a
        .app_subscribe("srv", &connection, "file:///r", "a|x|1", &never)
        .await
        .expect("subscribed");

    mcp.release(&a);
    until(|| sent(&fake, "resources/unsubscribe") == 1).await;

    assert_eq!(sent(&fake, "resources/unsubscribe"), 1);
    assert_eq!(tools(&b), 1, "b keeps the connection");
    assert!(fake.closed().is_empty());
}

#[tokio::test]
async fn a_new_subscriber_is_ordered_after_a_pending_cleanup_unsubscribe() {
    let scope = TaskScope::root("test", |_| {});
    let fake = subscribing_fake();
    let mcp = groups(&fake, &scope);
    let sessions = SessionWorkspaces::default();
    mcp.start(
        "/work/a",
        workspace(),
        vec![config("srv", McpIsolation::Workspace)],
    );
    let a = session_in(&sessions, "a", "/work/a");
    let manager_a = open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;
    let never = tokio_util::sync::CancellationToken::new();
    let connection = manager_a.app_connection("srv").expect("connected");
    manager_a
        .app_subscribe("srv", &connection, "file:///r", "a|x|1", &never)
        .await
        .expect("subscribed");

    // A leaves (the cleanup unsubscribe is queued) and B subscribes the same uri right away.
    mcp.release(&a);
    let connection = b.app_connection("srv").expect("connected");
    b.app_subscribe("srv", &connection, "file:///r", "b|x|1", &never)
        .await
        .expect("subscribed");
    settle().await;

    let order: Vec<String> = fake
        .received()
        .iter()
        .filter_map(|(_, message)| message["method"].as_str().map(str::to_owned))
        .filter(|method| method.starts_with("resources/"))
        .collect();
    assert_eq!(
        order.last().map(String::as_str),
        Some("resources/subscribe"),
        "B's subscription is the last word on the wire: {order:?}"
    );
}

#[tokio::test]
async fn a_dropped_unsubscribe_does_not_block_a_later_subscribe() {
    let scope = TaskScope::root("test", |_| {});
    let fake = subscribing_fake();
    let mcp = groups(&fake, &scope);
    let sessions = SessionWorkspaces::default();
    mcp.start(
        "/work/a",
        workspace(),
        vec![config("srv", McpIsolation::Workspace)],
    );
    let a = open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;
    let never = tokio_util::sync::CancellationToken::new();
    let connection = a.app_connection("srv").expect("connected");
    a.app_subscribe("srv", &connection, "file:///r", "a|x|1", &never)
        .await
        .expect("subscribed");

    // A's unsubscribe starts (the marker is held) and is cancelled before it finishes.
    let client_a = a.0.client("srv").expect("connected");
    let marker = client_a
        .wire_leave("file:///r")
        .expect("a was the only holder");
    let connection = b.app_connection("srv").expect("connected");
    let subscribing = b.app_subscribe("srv", &connection, "file:///r", "b|x|1", &never);
    tokio::pin!(subscribing);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut subscribing)
            .await
            .is_err(),
        "B waits for the unsubscribe"
    );
    drop(marker);

    tokio::time::timeout(std::time::Duration::from_secs(2), subscribing)
        .await
        .expect("the dropped unsubscribe released the waiter")
        .expect("subscribed");
}

#[tokio::test]
async fn a_cancelled_wait_for_an_unsubscribe_sends_no_subscribe() {
    let scope = TaskScope::root("test", |_| {});
    let fake = subscribing_fake();
    let mcp = groups(&fake, &scope);
    let sessions = SessionWorkspaces::default();
    mcp.start(
        "/work/a",
        workspace(),
        vec![config("srv", McpIsolation::Workspace)],
    );
    let a = open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;
    let never = tokio_util::sync::CancellationToken::new();
    let connection = a.app_connection("srv").expect("connected");
    a.app_subscribe("srv", &connection, "file:///r", "a|x|1", &never)
        .await
        .expect("subscribed");
    let client_a = a.0.client("srv").expect("connected");
    let _marker = client_a.wire_leave("file:///r").expect("only holder");

    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let connection = b.app_connection("srv").expect("connected");
    let result = b
        .app_subscribe("srv", &connection, "file:///r", "b|x|1", &cancel)
        .await;

    assert!(result.is_err());
    assert_eq!(sent(&fake, "resources/subscribe"), 1, "only A's request");
    settle().await;
    assert_eq!(
        sent(&fake, "resources/unsubscribe"),
        0,
        "no release for a request that was never sent"
    );
}

#[tokio::test]
async fn the_default_gives_every_session_its_own_connection() {
    let (fake, mcp, sessions, _scope) = started(McpIsolation::default());

    let a = open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;

    assert!(!Arc::ptr_eq(&a, &b));
    assert_eq!(connects(&fake), 2);
    assert_eq!((tools(&a), tools(&b)), (1, 1));
}

#[tokio::test]
async fn workspace_isolation_shares_one_connection_in_a_workspace() {
    let (fake, mcp, sessions, _scope) = started(McpIsolation::Workspace);

    let a = open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;

    assert_eq!(connects(&fake), 1, "one server process for both sessions");
    assert_eq!((tools(&a), tools(&b)), (1, 1));
    assert_eq!(mcp.hub.live(), 1);
}

#[tokio::test]
async fn different_workspaces_never_share() {
    let (fake, mcp, sessions, _scope) = started(McpIsolation::Workspace);
    mcp.start(
        "/work/b",
        workspace(),
        vec![config("srv", McpIsolation::Workspace)],
    );

    open(&mcp, &sessions, "a", "/work/a").await;
    open(&mcp, &sessions, "b", "/work/b").await;
    open(&mcp, &sessions, "c", "/work/b").await;

    assert_eq!(connects(&fake), 2);
    assert_eq!(mcp.hub.live(), 2);
}

#[tokio::test]
async fn closing_one_session_keeps_the_shared_connection_for_the_other() {
    let (fake, mcp, sessions, _scope) = started(McpIsolation::Workspace);
    let a = session_in(&sessions, "a", "/work/a");
    open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;

    mcp.release(&a);
    settle().await;
    assert!(fake.closed().is_empty(), "b still uses the connection");
    assert_eq!(tools(&b), 1);

    mcp.release(&session_in(&sessions, "b", "/work/a"));
    settle().await;
    assert_eq!(fake.closed(), ["srv"], "the last session closed it");
    assert_eq!(mcp.hub.live(), 0);

    // A later session opens a fresh connection.
    open(&mcp, &sessions, "c", "/work/a").await;
    assert_eq!(connects(&fake), 2);
}

#[tokio::test]
async fn closing_a_session_isolated_session_leaves_the_other_connected() {
    let (fake, mcp, sessions, _scope) = started(McpIsolation::Session);
    let a = session_in(&sessions, "a", "/work/a");
    open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;

    mcp.release(&a);
    settle().await;

    assert_eq!(tools(&b), 1);
    assert_eq!(connects(&fake), 2);
}

#[tokio::test]
async fn a_list_change_reaches_every_session_of_a_shared_connection() {
    let scope = TaskScope::root("test", |_| {});
    let count = Arc::new(AtomicUsize::new(1));
    let fake = fake_with(count.clone());
    let mcp = groups(&fake, &scope);
    let sessions = SessionWorkspaces::default();
    mcp.start(
        "/work/a",
        workspace(),
        vec![config("srv", McpIsolation::Workspace)],
    );
    let a = open(&mcp, &sessions, "a", "/work/a").await;
    let b = open(&mcp, &sessions, "b", "/work/a").await;

    count.store(3, Ordering::SeqCst);
    fake.push(
        "srv",
        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
    );
    until(|| tools(&a) == 3 && tools(&b) == 3).await;

    assert_eq!((tools(&a), tools(&b)), (3, 3));
}

#[tokio::test]
async fn a_closed_shared_connection_is_reopened_by_the_next_session() {
    let (fake, mcp, sessions, _scope) = started(McpIsolation::Workspace);
    open(&mcp, &sessions, "a", "/work/a").await;

    fake.drop_server("srv", false);
    until(|| mcp.hub.live() == 0).await;
    assert_eq!(mcp.hub.live(), 0, "the dead connection left the table");

    let b = open(&mcp, &sessions, "b", "/work/a").await;
    assert_eq!(connects(&fake), 2);
    assert_eq!(tools(&b), 1);
}
