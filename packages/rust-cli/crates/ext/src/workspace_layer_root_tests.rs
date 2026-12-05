//! The process root's re-read (specs/fork-rust-helper-plugins-live.md): the desktop agent re-reads the workspace
//! it was started in at each session open, so a plugin another process installed reaches new sessions.

use super::*;
use crate::Plugins;

/// A layer for the process root (`/w`) whose plugin dir holds a plugin the startup set did not have: the re-read
/// after another process installed it.
fn root_layer(
    fake: &Arc<FakeMcp>,
    scope: &TaskScope,
    process_reread: bool,
) -> (Arc<WorkspaceMcp>, WorkspaceLayer) {
    let process = Arc::new(McpManager::new(
        fake.clone(),
        scope.spawner(),
        McpSettings::default(),
        crate::clock_tests::clock(),
    ));
    let mcp = Arc::new(WorkspaceMcp::new(
        fake.clone(),
        scope.spawner(),
        McpSettings::default(),
        crate::clock_tests::clock(),
        None,
        process,
    ));
    let files = Arc::new(
        rust_cli_kernel_api::testing::MemoryEnvironment::new(crate::test_support::facts())
            .with_file(
                "/plugins/kit/hooks/hooks.json",
                r#"{"hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": "kit.sh"}]}]}}"#,
            ),
    );
    let layer = WorkspaceLayer::new(
        files,
        mcp.clone(),
        vec![crate::EnvPath::new("/plugins/kit")],
        Vec::new(),
        Some(workspace()),
    );
    if process_reread {
        layer.enable_process_reread();
    }
    (mcp, layer)
}

fn counting_sink(layer: &WorkspaceLayer) -> Arc<std::sync::atomic::AtomicUsize> {
    let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    layer.set_plugin_hooks_sink({
        let fired = fired.clone();
        Box::new(move |_, _| {
            fired.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
    });
    fired
}

/// A re-read of the process root that differs from the set the process started with installs a slot, so a session
/// opened afterwards sees the plugin.
#[tokio::test]
async fn a_changed_process_root_re_read_installs_a_slot() {
    let scope = TaskScope::root("test", |_| {});
    let fake: Arc<FakeMcp> = Arc::new(FakeMcp::default());
    let (mcp, layer) = root_layer(&fake, &scope, true);
    let fired = counting_sink(&layer);
    layer.set_loader(Arc::new(Fixed(Some(config_with_server("project-server")))));
    layer.note_process_plugins(&Plugins::default());

    layer.load(&workspace()).await;

    let plugins = layer.plugins_of(&workspace()).expect("the root has a slot");
    assert_eq!(plugins.0.len(), 1, "the installed plugin is in the slot");
    assert_eq!(names(&mcp, "/w"), ["project-server"]);
    assert_eq!(fired.load(std::sync::atomic::Ordering::SeqCst), 1);
    // The next open reads the same set again: nothing is installed a second time.
    layer.load(&workspace()).await;
    assert_eq!(fired.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// With no plugin change the root keeps serving from the process group: no slot, no group, no hooks sink call.
#[tokio::test]
async fn an_unchanged_process_root_re_read_installs_nothing() {
    let scope = TaskScope::root("test", |_| {});
    let fake: Arc<FakeMcp> = Arc::new(FakeMcp::default());
    let (mcp, layer) = root_layer(&fake, &scope, true);
    let fired = counting_sink(&layer);
    layer.set_loader(Arc::new(Fixed(Some(config_with_server("project-server")))));
    let started = crate::plugins::load_all(
        layer.files.as_ref(),
        &workspace(),
        &[crate::EnvPath::new("/plugins/kit")],
        &PluginSources::default(),
    )
    .await
    .plugins;
    layer.note_process_plugins(&started);

    layer.load(&workspace()).await;

    assert!(layer.plugins_of(&workspace()).is_none());
    assert!(
        mcp.group("/w").is_none(),
        "no second group duplicates the process connections"
    );
    assert_eq!(fired.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// An `enabled: false` declaration stays listed (disabled, never connected) in a root session after a slot installs,
/// as `Ext::start` registers it for the process.
#[tokio::test]
async fn a_root_slot_keeps_disabled_declarations_listed() {
    let scope = TaskScope::root("test", |_| {});
    let fake: Arc<FakeMcp> = Arc::new(FakeMcp::default());
    let (mcp, layer) = root_layer(&fake, &scope, true);
    let mut config = config_with_server("project-server");
    config.disabled = config_with_server("off-server").servers;
    layer.set_loader(Arc::new(Fixed(Some(config))));
    layer.note_process_plugins(&Plugins::default());
    layer.load(&workspace()).await;
    let sessions = rust_cli_kernel_api::workspace_key::SessionWorkspaces::default();
    let session = rust_cli_kernel_api::ids::SessionId::new("s");
    sessions.record(&session, workspace());

    let infos = mcp.for_session(&sessions, &session).server_infos();

    let off = infos.iter().find(|info| info.name == "off-server");
    assert!(
        off.is_some_and(|info| info.state == rust_cli_kernel_api::manage::McpServerState::Disabled),
        "the disabled declaration is listed, not connected"
    );
    // A re-read with the same declarations installs nothing.
    let fired = counting_sink(&layer);
    layer.load(&workspace()).await;
    assert_eq!(fired.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// The TUI and `-p` serve one session from the process group: the root is never loaded there.
#[tokio::test]
async fn without_process_reread_the_root_is_never_loaded() {
    let scope = TaskScope::root("test", |_| {});
    let fake: Arc<FakeMcp> = Arc::new(FakeMcp::default());
    let (mcp, layer) = root_layer(&fake, &scope, false);
    layer.set_loader(Arc::new(Fixed(Some(config_with_server("project-server")))));
    layer.note_process_plugins(&Plugins::default());

    layer.load(&workspace()).await;

    assert!(layer.plugins_of(&workspace()).is_none());
    assert!(mcp.group("/w").is_none());
}

/// A root session that opened before the change keeps the process group (Node: a change applies to a new or
/// restarted session); one that opens after it gets a manager of its own from the new template. Releasing the
/// pinned one does not shut the process group down.
#[tokio::test]
async fn an_open_root_session_keeps_the_process_group_after_the_change() {
    let scope = TaskScope::root("test", |_| {});
    let fake: Arc<FakeMcp> = Arc::new(FakeMcp::default());
    let (mcp, layer) = root_layer(&fake, &scope, true);
    layer.set_loader(Arc::new(Fixed(Some(config_with_server("project-server")))));
    layer.note_process_plugins(&Plugins::default());
    let sessions = rust_cli_kernel_api::workspace_key::SessionWorkspaces::default();
    let before = rust_cli_kernel_api::ids::SessionId::new("before");
    let after = rust_cli_kernel_api::ids::SessionId::new("after");

    sessions.record(&before, workspace());
    let first = mcp.for_session(&sessions, &before);
    assert!(Arc::ptr_eq(&first, mcp.process()));

    layer.load(&workspace()).await;
    sessions.record(&after, workspace());
    let second = mcp.for_session(&sessions, &after);

    assert!(Arc::ptr_eq(
        &mcp.for_session(&sessions, &before),
        mcp.process()
    ));
    assert!(!Arc::ptr_eq(&second, mcp.process()));
    assert_eq!(
        second
            .server_infos()
            .into_iter()
            .map(|info| info.name)
            .collect::<Vec<_>>(),
        ["project-server"]
    );
    mcp.release(&before);
    assert!(
        !mcp.process().is_shut_down(),
        "releasing a session pinned to the process group leaves the group running"
    );
}
