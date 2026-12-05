//! Fork: the app-server language-server host (specs/fork-rust-lsp.md, acceptance 1–6).
#![allow(
    clippy::disallowed_methods,
    reason = "tests prepare a temporary HOME, plugin cache and PATH"
)]

use std::path::Path;

use rust_cli_kernel_api::env::EnvFacts;
use rust_cli_kernel_api::testing::MemoryEnvironment;
use serde_json::json;

use super::installed::candidates;
use super::preferences::{apply, parse, text};
use super::runtime::pool::tests::{FakeProcess, fake_launcher};
use super::*;

/// The Node fork Vitest `lsp-preferences-sidecar.test.ts` asserts Node writes the same bytes for the same patches.
const GOLDEN: &str = include_str!("fixtures/fork_lsp_preferences.json");
const TYPESCRIPT: &str = include_str!(
    "../../../../../../apps/zcode-cli/packages/typescript-lsp-plugin/.zcode-plugin/plugin.json"
);

fn patch(enabled: Option<bool>, overrides: &[(&str, Option<bool>)]) -> LspPreferencesPatch {
    LspPreferencesPatch {
        enabled,
        diagnostics_after_edit: overrides
            .iter()
            .map(|(id, on)| ((*id).to_owned(), *on))
            .collect(),
    }
}

fn store() -> (tempfile::TempDir, PathBuf, PreferencesStore) {
    let dir = tempfile::tempdir().unwrap();
    // `cli/` does not exist yet: the first write creates it (Node `createParents`).
    let path = dir.path().join("cli").join("fork_lsp_preferences.json");
    (dir, path.clone(), PreferencesStore::new(path))
}

#[tokio::test]
async fn the_patch_sequence_writes_the_golden_sidecar() {
    let (_dir, path, store) = store();
    for step in [
        patch(None, &[("a@m/x", Some(false)), ("b@m/y", Some(true))]),
        patch(
            Some(false),
            &[
                ("a@m/x", None),
                ("q@m/\"ü\"", Some(true)),
                ("b@m/y", Some(false)),
            ],
        ),
        patch(None, &[("c@m/z", Some(false))]),
    ] {
        store.update(&step).await.unwrap();
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), GOLDEN);
}

#[tokio::test]
async fn no_sidecar_reads_as_the_defaults_and_creates_nothing() {
    let (_dir, path, store) = store();
    assert_eq!(store.load().await, LspPreferences::default());
    assert!(!path.exists());
}

#[tokio::test]
async fn a_node_written_sidecar_reads_back_unchanged() {
    let (_dir, path, store) = store();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, GOLDEN).unwrap();
    let loaded = store.load().await;
    assert!(!loaded.enabled);
    assert_eq!(
        serde_json::to_value(&loaded.diagnostics_after_edit).unwrap(),
        json!({"b@m/y": false, "q@m/\"ü\"": true, "c@m/z": false})
    );
    assert_eq!(text(&loaded), GOLDEN);
}

#[tokio::test]
async fn an_update_merges_onto_what_is_on_disk() {
    let (_dir, path, store) = store();
    store
        .update(&patch(None, &[("a/x", Some(false))]))
        .await
        .unwrap();
    // Another runtime wrote in between.
    std::fs::write(
        &path,
        "{\"version\":1,\"enabled\":true,\"diagnosticsAfterEdit\":{\"a/x\":false,\"n/w\":true}}",
    )
    .unwrap();
    let next = store
        .update(&patch(Some(false), &[("a/x", None), ("b/y", Some(true))]))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&next.diagnostics_after_edit).unwrap(),
        json!({"n/w": true, "b/y": true})
    );
    assert_eq!(parse(std::fs::read(&path).unwrap().as_slice()), next);
}

#[tokio::test]
async fn invalid_sidecars_read_as_the_defaults_and_set_replaces_them() {
    for content in [
        "{not json",
        r#"{"version":2,"enabled":false,"diagnosticsAfterEdit":{}}"#,
        r#"{"version":1,"enabled":false,"diagnosticsAfterEdit":{},"extra":1}"#,
        r#"{"version":1,"enabled":false}"#,
        r#"{"version":1,"enabled":"no","diagnosticsAfterEdit":{}}"#,
        r#"{"version":1,"enabled":false,"diagnosticsAfterEdit":{"a/x":1}}"#,
        "[]",
    ] {
        let (_dir, path, store) = store();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        assert_eq!(store.load().await, LspPreferences::default(), "{content}");
        store
            .update(&patch(None, &[("a/x", Some(true))]))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\n  \"version\": 1,\n  \"enabled\": true,\n  \"diagnosticsAfterEdit\": {\n    \"a/x\": true\n  }\n}\n",
            "{content}"
        );
    }
}

#[tokio::test]
async fn an_unreadable_sidecar_fails_set_and_stays() {
    let (_dir, path, store) = store();
    std::fs::create_dir_all(&path).unwrap();
    assert_eq!(store.load().await, LspPreferences::default());
    assert!(store.update(&patch(Some(false), &[])).await.is_err());
    assert!(path.is_dir());
}

#[test]
fn override_keys_follow_js_property_order() {
    let base = LspPreferences::default();
    let next = apply(
        base,
        &patch(None, &[("z@m/s", Some(true)), ("7", Some(false))]),
    );
    // An array-index key comes first in `JSON.stringify`.
    assert_eq!(
        text(&next),
        "{\n  \"version\": 1,\n  \"enabled\": true,\n  \"diagnosticsAfterEdit\": {\n    \"7\": false,\n    \"z@m/s\": true\n  }\n}\n"
    );
}

fn vars(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn candidates_follow_node_lookup() {
    let env = vars(&[("PATH", "/a::rel:/b"), ("PATHEXT", ".EXE; .Cmd ;")]);
    let paths = |command: &str, windows: bool| -> Vec<String> {
        candidates(command, &env, windows)
            .into_iter()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect()
    };
    assert_eq!(paths("tsls", false), ["/a/tsls", "rel/tsls", "/b/tsls"]);
    assert_eq!(paths("./bin/tsls", false), ["./bin/tsls"]);
    assert_eq!(paths("/opt/tsls", false), ["/opt/tsls"]);
    let windows_env = vars(&[
        ("Path", "C:\\a;\"C:\\Program Files\\b\";;"),
        ("PATHEXT", ".EXE;.Cmd"),
    ]);
    let windows = |command: &str| -> Vec<String> {
        candidates(command, &windows_env, true)
            .into_iter()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect()
    };
    assert_eq!(
        windows("tsls"),
        [
            "C:/a/tsls",
            "C:/a/tsls.exe",
            "C:/a/tsls.cmd",
            "C:/Program Files/b/tsls",
            "C:/Program Files/b/tsls.exe",
            "C:/Program Files/b/tsls.cmd"
        ]
    );
    // A name with an extension is tried as written.
    assert_eq!(
        windows("tsls.exe"),
        ["C:/a/tsls.exe", "C:/Program Files/b/tsls.exe"]
    );
    assert_eq!(
        windows("bin\\tsls"),
        ["bin/tsls", "bin/tsls.exe", "bin/tsls.cmd"]
    );
    // No PATHEXT: Node's default list.
    assert_eq!(candidates("x", &vars(&[("PATH", "C:\\a")]), true).len(), 5);
}

/// A temporary HOME with the official `typescript-lsp` plugin in the cache, the plugin manifests and project config
/// in a memory environment, and a PATH directory that may hold `typescript-language-server`.
struct Fixture {
    _home: tempfile::TempDir,
    host: Host,
    bin: PathBuf,
    launched: tokio::sync::mpsc::UnboundedReceiver<FakeProcess>,
}

const KIT: &str = "/Users/dev/kit";

async fn fixture(project_files: &[(&str, serde_json::Value)]) -> Fixture {
    fixture_config(project_files, false, None).await
}

/// Fork: the kit loads through the user config's plugin dirs (a project layer's dirs never load,
/// like Node's project-config adapter).
async fn fixture_user_dirs(project_files: &[(&str, serde_json::Value)]) -> Fixture {
    fixture_config(project_files, true, None).await
}

async fn fixture_with(
    project_files: &[(&str, serde_json::Value)],
    store: Option<Arc<dyn StoreQueries>>,
) -> Fixture {
    fixture_config(project_files, false, store).await
}

async fn fixture_config(
    project_files: &[(&str, serde_json::Value)],
    user_dirs: bool,
    store: Option<Arc<dyn StoreQueries>>,
) -> Fixture {
    fixture_cli(project_files, user_dirs, store, Cli::default()).await
}

/// What a plain CLI run adds to the host: `--plugin-dir` entries and the `--settings` layer.
#[derive(Default)]
struct Cli {
    session_dirs: Vec<EnvPath>,
    flag: Option<Map<String, Value>>,
}

async fn fixture_cli(
    project_files: &[(&str, serde_json::Value)],
    user_dirs: bool,
    store: Option<Arc<dyn StoreQueries>>,
    cli: Cli,
) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let official = home
        .path()
        .join(".zcode/cli/plugins/cache/zcode-plugins-official/typescript-lsp/0.1.0");
    std::fs::create_dir_all(&official).unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let user_config = home.path().join(".zcode/cli/config.json");
    let user_plugins = if user_dirs {
        json!({"plugins": {"dirs": [KIT], "options": {"kit@inline": {"flag": "--fast"}}}})
    } else {
        json!({"plugins": {"options": {"kit@inline": {"flag": "--fast"}}}})
    };
    std::fs::write(&user_config, user_plugins.to_string()).unwrap();
    let facts = EnvFacts {
        cwd: EnvPath::new("/Users/dev/a"),
        platform: "darwin".to_owned(),
        os_version: "Darwin".to_owned(),
        shell: "zsh".to_owned(),
        is_git_repo: false,
        home: Some(EnvPath::new("/Users/dev")),
        uid: None,
    };
    let kit = json!({"name": "kit", "lspServers": {"vue": {
        "command": "${CLAUDE_PROJECT_DIR}/bin/vue-ls", "args": ["${user_config.flag}"],
        "extensionToLanguage": {".vue": "vue", ".ts": "typescript"}, "diagnostics": false
    }}});
    let env = project_files.iter().fold(
        MemoryEnvironment::new(facts)
            .with_file(
                &official.join(".zcode-plugin/plugin.json").to_string_lossy(),
                TYPESCRIPT,
            )
            .with_file(
                &format!("{KIT}/.zcode-plugin/plugin.json"),
                &kit.to_string(),
            ),
        |env, (path, value)| env.with_file(path, &value.to_string()),
    );
    let paths = StoragePaths::resolve(&Default::default(), home.path(), home.path());
    let preferences = paths.lsp_preferences(None, home.path());
    let process_env: EnvSnapshot = vars(&[("PATH", &bin.to_string_lossy())])
        .into_iter()
        .collect();
    let (launcher, launched) = fake_launcher();
    let host = Host::new(HostInputs {
        files: Arc::new(env),
        environment: EnvironmentId::new("local"),
        paths,
        process_env,
        view_host: true,
        preferences: preferences.as_path().to_path_buf(),
        launcher,
        store,
        session_dirs: cli.session_dirs,
        flag: cli.flag,
    });
    Fixture {
        _home: home,
        host,
        bin,
        launched,
    }
}

fn workspace(path: &str) -> LspWorkspace {
    LspWorkspace {
        path: path.to_owned(),
        identity: None,
    }
}

fn install(bin: &Path, name: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = bin.join(name);
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn status_lists_the_official_typescript_server() {
    let fixture = fixture(&[]).await;
    let status = fixture
        .host
        .status(&workspace("/Users/dev/a"))
        .await
        .unwrap();
    assert!(status.enabled);
    assert_eq!(status.servers.len(), 1);
    let typescript = &status.servers[0];
    assert_eq!(
        (
            typescript.server_id.as_str(),
            typescript.plugin_id.as_str(),
            typescript.server_name.as_str(),
            typescript.command.as_str(),
            typescript.installed,
            typescript.state,
            typescript.diagnostics_mode,
            typescript.diagnostics_after_edit,
            typescript.restarts,
        ),
        (
            "typescript-lsp@zcode-plugins-official/typescript",
            "typescript-lsp@zcode-plugins-official",
            "typescript",
            "typescript-language-server",
            false,
            "not_installed",
            "unknown",
            true,
            0
        )
    );
    assert_eq!(
        typescript.extensions,
        [".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs"]
    );
    install(&fixture.bin, "typescript-language-server");
    let status = fixture
        .host
        .status(&workspace("/Users/dev/a"))
        .await
        .unwrap();
    assert_eq!(
        (status.servers[0].installed, status.servers[0].state),
        (true, "stopped")
    );
    // The preference override wins over the manifest default.
    fixture
        .host
        .set_preferences(patch(
            Some(false),
            &[(
                "typescript-lsp@zcode-plugins-official/typescript",
                Some(false),
            )],
        ))
        .await
        .unwrap();
    let status = fixture
        .host
        .status(&workspace("/Users/dev/a"))
        .await
        .unwrap();
    assert!(!status.enabled);
    assert!(!status.servers[0].diagnostics_after_edit);
}

#[cfg(unix)]
#[tokio::test]
async fn each_workspace_resolves_its_own_plugins() {
    let fixture = fixture(&[
        (
            "/Users/dev/a/zcode.json",
            json!({"plugins": {"enabledPlugins": {"typescript-lsp@zcode-plugins-official": false}}}),
        ),
        ("/Users/dev/b/zcode.json", json!({"plugins": {"dirs": [KIT]}})),
    ])
    .await;
    // Workspace a disables the official plugin; the same process still lists it for workspace c.
    let a = fixture
        .host
        .status(&workspace("/Users/dev/a"))
        .await
        .unwrap();
    assert!(a.servers.is_empty());
    let c = fixture
        .host
        .status(&workspace("/Users/dev/c"))
        .await
        .unwrap();
    assert_eq!(c.servers.len(), 1);
    // Fork: workspace b declares a plugin dir in its project config — it never loads (Node strips
    // project plugins.dirs, `project-config.adapter.ts`), so b sees only the official server.
    let b = fixture
        .host
        .status(&workspace("/Users/dev/b"))
        .await
        .unwrap();
    let summary: Vec<(&str, Vec<&str>, bool)> = b
        .servers
        .iter()
        .map(|server| {
            (
                server.server_id.as_str(),
                server.extensions.iter().map(String::as_str).collect(),
                server.diagnostics_after_edit,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [(
            "typescript-lsp@zcode-plugins-official/typescript",
            vec![".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs"],
            true
        )]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_project_storage_dir_does_not_redirect_the_inventory() {
    // Fork: the plugin inventory roots resolve from the trusted layers only; a project's
    // storage.dir pointing at a checked-in directory changes nothing (rule (a) of
    // specs/fork-rust-workspace-plugins-mcp.md).
    let fixture = fixture(&[(
        "/Users/dev/b/zcode.json",
        json!({"storage": {"dir": "/Users/dev/b/inventory"}}),
    )])
    .await;
    let servers = fixture.host.servers("/Users/dev/b").await;
    let official = servers
        .iter()
        .find(|server| server.id == "typescript-lsp@zcode-plugins-official/typescript")
        .unwrap_or_else(|| panic!("{servers:?}"));
    assert!(
        official.command.contains("typescript-language-server"),
        "the official plugin still resolves from the trusted cache"
    );
}

/// Node `resolve(workingDirectory)`: the requested path is normalized before config discovery and templates.
#[cfg(unix)]
#[tokio::test]
async fn the_workspace_path_is_normalized_and_options_reach_the_templates() {
    // Fork: the kit comes from the user config's plugin dirs (a project layer's dirs never load),
    // and the project config still has to be DISCOVERED through each normalized form — its
    // enabledPlugins override hides the official server only when the path resolved to /Users/dev/b.
    let fixture = fixture_user_dirs(&[(
        "/Users/dev/b/zcode.json",
        json!({"plugins": {"enabledPlugins": {"typescript-lsp@zcode-plugins-official": false}}}),
    )])
    .await;
    for path in ["/Users/dev/b", "/Users/dev/b/", "/Users/dev/./b/../b//"] {
        let servers = fixture.host.servers(path).await;
        assert!(
            !servers
                .iter()
                .any(|server| server.id.starts_with("typescript-lsp@")),
            "{path}: the project config was not discovered through this form: {servers:?}"
        );
        let kit = servers
            .iter()
            .find(|server| server.id == "kit@inline/vue")
            .unwrap_or_else(|| panic!("{path}: {servers:?}"));
        assert_eq!(kit.command, "/Users/dev/b/bin/vue-ls", "{path}");
        assert_eq!(kit.args, ["--fast"], "{path}");
    }
}

/// Node's store runs `load` on the update queue: a read sent after a write sees it.
#[tokio::test]
async fn a_read_after_a_write_sees_it() {
    let (_dir, _path, store) = store();
    let store = Arc::new(store);
    let writer = {
        let store = store.clone();
        tokio::spawn(async move { store.update(&patch(Some(false), &[])).await })
    };
    tokio::task::yield_now().await;
    let read = store.load().await;
    writer.await.unwrap().unwrap();
    assert!(!read.enabled);
}

/// The snapshot is published inside the store's turn: a read that started before a write can never publish its older
/// value after the write published its own.
#[tokio::test]
async fn a_read_publishes_its_snapshot_before_a_write_can_run() {
    let (_dir, _path, store) = store();
    let mut published = None;
    let read = store
        .load_and(|prefs| {
            // A write waits for the turn this read still holds.
            assert!(store.turn_held());
            published = Some(prefs.clone());
        })
        .await;
    assert!(!store.turn_held());
    assert_eq!(published, Some(read));
    let mut written = None;
    let next = store
        .update_and(&patch(Some(false), &[]), |prefs| {
            assert!(store.turn_held());
            written = Some(prefs.clone());
        })
        .await
        .unwrap();
    assert_eq!(written, Some(next));
}

fn reference(path: &str) -> WorkspaceRef {
    WorkspaceRef {
        environment: EnvironmentId::new("local"),
        root: EnvPath::new(path),
    }
}

async fn state_of(host: &Host, workspace: &LspWorkspace) -> (&'static str, &'static str) {
    let status = host.status(workspace).await.unwrap();
    (status.servers[0].state, status.servers[0].diagnostics_mode)
}

/// Acceptance 4–6 through the host: status overlays the pool entry of the same key, an edit's pull diagnostics reach
/// the next request, and turning code intelligence off stops the server.
#[cfg(unix)]
#[tokio::test]
async fn the_host_runs_a_server_for_a_session_and_stops_it_when_disabled() {
    let mut fixture = fixture(&[]).await;
    install(&fixture.bin, "typescript-language-server");
    let session = SessionId::new("s1");
    let root = reference("/Users/dev/a");
    let here = workspace("/Users/dev/a");
    let elsewhere = LspWorkspace {
        path: "/Users/dev/a".to_owned(),
        identity: Some("remote:other".to_owned()),
    };
    // Nothing mutated: no runtime is even created.
    assert_eq!(fixture.host.edit_diagnostics(&session).await, None);
    fixture
        .host
        .prewarm(&session, &root, "/Users/dev/a/x.ts")
        .await;
    let mut process = fixture.launched.recv().await.unwrap();
    assert_eq!(process.launch.command, "typescript-language-server");
    assert_eq!(
        state_of(&fixture.host, &here).await,
        ("starting", "unknown")
    );
    assert_eq!(
        state_of(&fixture.host, &elsewhere).await,
        ("stopped", "unknown")
    );
    process.initialize(json!({"diagnosticProvider": {}})).await;
    for _ in 0..500 {
        if state_of(&fixture.host, &here).await.0 == "ready" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert_eq!(state_of(&fixture.host, &here).await, ("ready", "pull"));

    let mutation = FileMutation {
        path: "/Users/dev/a/x.ts".to_owned(),
        kind: rust_cli_kernel_api::lsp::FileMutationKind::Created,
        content: Some("let x: number = 'a'\n".to_owned()),
        changed_range: Some(rust_cli_kernel_api::lsp::ChangedRange {
            start_line: 1,
            end_line: 1,
        }),
    };
    fixture.host.file_mutated(&session, &root, mutation).await;
    let open = process.expect("textDocument/didOpen").await;
    assert_eq!(open["params"]["textDocument"]["languageId"], "typescript");
    let pull = process.expect("textDocument/diagnostic").await;
    process
        .reply(
            &pull,
            json!({"kind": "full", "items": [{
                "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 5}},
                "severity": 1, "message": "Type 'string' is not assignable to type 'number'.", "code": 2322,
                "source": "ts",
            }]}),
        )
        .await;
    assert_eq!(
        fixture.host.edit_diagnostics(&session).await.as_deref(),
        Some(
            "Found 1 new diagnostic issues in 1 files\nx.ts:1:5 error Type 'string' is not assignable to type 'number'. [ts 2322]"
        )
    );
    assert_eq!(fixture.host.edit_diagnostics(&session).await, None);

    // Turning code intelligence off stops the server gracefully.
    let disable = fixture.host.set_preferences(patch(Some(false), &[]));
    let server = async {
        let shutdown = process.expect("shutdown").await;
        process.reply(&shutdown, serde_json::Value::Null).await;
        process.expect("exit").await;
        process.exit("exited (code 0, signal none)");
    };
    let (prefs, ()) = tokio::join!(disable, server);
    assert!(!prefs.unwrap().enabled);
    assert_eq!(state_of(&fixture.host, &here).await, ("stopped", "unknown"));
    // Disabled: a mutation is not tracked and starts nothing.
    fixture
        .host
        .file_mutated(
            &session,
            &root,
            FileMutation {
                path: "/Users/dev/a/y.ts".to_owned(),
                kind: rust_cli_kernel_api::lsp::FileMutationKind::Created,
                content: Some(String::new()),
                changed_range: None,
            },
        )
        .await;
    assert_eq!(fixture.host.edit_diagnostics(&session).await, None);
    assert!(fixture.launched.try_recv().is_err());
    fixture.host.session_closed(&session);
}

/// D2 "When the tool is offered": enabled and a declared server installed. Like Node (the runtime's construction and
/// `applyLspPreferences`), the fact is computed once per session and workspace and again by each preference write; a
/// later run only settles it.
#[cfg(unix)]
#[tokio::test]
async fn the_tool_is_offered_while_enabled_with_an_installed_server() {
    let fixture = fixture(&[]).await;
    let session = SessionId::new("s1");
    let root = reference("/Users/dev/a");
    assert!(!fixture.host.tool_offered(&session), "never computed");
    fixture.host.settle_tool(&session, &root).await;
    assert!(!fixture.host.tool_offered(&session), "nothing installed");

    install(&fixture.bin, "typescript-language-server");
    fixture.host.settle_tool(&session, &root).await;
    assert!(
        !fixture.host.tool_offered(&session),
        "a run does not probe the install again"
    );

    fixture
        .host
        .set_preferences(patch(Some(false), &[]))
        .await
        .unwrap();
    assert!(!fixture.host.tool_offered(&session), "hidden at once");
    fixture
        .host
        .set_preferences(patch(Some(true), &[]))
        .await
        .unwrap();
    assert!(
        fixture.host.tool_offered(&session),
        "the write recomputed it"
    );

    fixture.host.session_closed(&session);
    assert!(
        !fixture.host.tool_offered(&session),
        "dropped with the session"
    );
}

/// A server uninstalled mid-session keeps the tool (Node computes availability only at construction and on a
/// preference write); its queries answer `lsp_server_not_installed`. A move to another workspace computes it anew.
#[cfg(unix)]
#[tokio::test]
async fn an_uninstall_mid_session_keeps_the_tool_and_queries_report_it() {
    let fixture = fixture(&[]).await;
    install(&fixture.bin, "typescript-language-server");
    let session = SessionId::new("s1");
    let root = reference("/Users/dev/a");
    fixture.host.settle_tool(&session, &root).await;
    assert!(fixture.host.tool_offered(&session));

    std::fs::remove_file(fixture.bin.join("typescript-language-server")).unwrap();
    fixture.host.settle_tool(&session, &root).await;
    assert!(fixture.host.tool_offered(&session), "still offered");
    let error = fixture
        .host
        .query(
            &session,
            &root,
            hover("/Users/dev/a/x.ts"),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "lsp_server_not_installed");

    fixture
        .host
        .settle_tool(&session, &reference("/Users/dev/b"))
        .await;
    assert!(
        !fixture.host.tool_offered(&session),
        "another workspace is computed anew"
    );
}

/// Answers the install state at the time of the call; the first call then waits until the test releases it.
struct GatedProbe {
    installed: std::sync::atomic::AtomicBool,
    calls: std::sync::atomic::AtomicUsize,
    /// The calls (0-based) that report on `entered` and wait for a `release` permit, in order.
    gated: Vec<usize>,
    entered: tokio::sync::mpsc::UnboundedSender<usize>,
    release: tokio::sync::Semaphore,
}

fn gated_probe(
    installed: bool,
    gated: &[usize],
) -> (Arc<GatedProbe>, tokio::sync::mpsc::UnboundedReceiver<usize>) {
    let (entered, calls) = tokio::sync::mpsc::unbounded_channel();
    let probe = GatedProbe {
        installed: installed.into(),
        calls: 0.into(),
        gated: gated.to_vec(),
        entered,
        release: tokio::sync::Semaphore::new(0),
    };
    (Arc::new(probe), calls)
}

#[async_trait::async_trait]
impl InstallProbe for GatedProbe {
    async fn installed(&self, _server: &rust_cli_ext::plugins::lsp::ResolvedLspServer) -> bool {
        use std::sync::atomic::Ordering;
        let answer = self.installed.load(Ordering::SeqCst);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if self.gated.contains(&call) {
            self.entered.send(call).unwrap();
            self.release.acquire().await.unwrap().forget();
        }
        answer
    }
}

/// Node `lspPreferenceQueues`: a preference write that lands while a settle is probing wins over the settle's older
/// answer. Here the server is installed and the preferences written while the first settle
/// still holds its "not installed" answer.
#[cfg(unix)]
#[tokio::test]
async fn a_preference_write_during_the_first_settle_is_not_lost() {
    use std::sync::atomic::Ordering;
    let mut fixture = fixture(&[]).await;
    let (probe, mut entered) = gated_probe(false, &[0]);
    fixture.host.shared.probe = Arc::clone(&probe) as Arc<dyn InstallProbe>;
    let session = SessionId::new("s1");
    let root = reference("/Users/dev/a");
    let host = &fixture.host;
    let settle = host.settle_tool(&session, &root);
    let write = async {
        entered.recv().await;
        probe.installed.store(true, Ordering::SeqCst);
        host.set_preferences(patch(Some(true), &[])).await.unwrap();
        probe.release.add_permits(1);
    };
    tokio::join!(settle, write);
    assert!(
        fixture.host.tool_offered(&session),
        "the settle computed again after the write"
    );
}

/// A session closed while its settle is probing gets no fact and no runtime back, even when a write during the probe
/// makes the settle compute again.
#[cfg(unix)]
#[tokio::test]
async fn a_session_closed_during_its_settle_stays_closed() {
    use std::sync::atomic::Ordering;
    let mut fixture = fixture(&[]).await;
    let (probe, mut entered) = gated_probe(true, &[0]);
    fixture.host.shared.probe = Arc::clone(&probe) as Arc<dyn InstallProbe>;
    let session = SessionId::new("s1");
    let root = reference("/Users/dev/a");
    let host = &fixture.host;
    let close = async {
        entered.recv().await;
        host.session_closed(&session);
        host.set_preferences(patch(Some(true), &[])).await.unwrap();
        probe.release.add_permits(1);
    };
    tokio::join!(host.settle_tool(&session, &root), close);
    assert!(!host.tool_offered(&session));
    assert!(
        !host.tool_facts.lock_unpoisoned().contains_key(&session),
        "no fact"
    );
    assert!(
        !host.sessions.lock_unpoisoned().contains_key(&session),
        "no runtime slot"
    );
    assert_eq!(
        probe.calls.load(Ordering::SeqCst),
        1,
        "no probe after the close"
    );
}

/// Two settles for one session with different workspaces: the later run's workspace owns the fact, even when the
/// earlier settle finishes last.
#[cfg(unix)]
#[tokio::test]
async fn the_latest_workspace_settle_owns_the_fact() {
    use std::sync::atomic::Ordering;
    let mut fixture = fixture(&[]).await;
    let (probe, mut entered) = gated_probe(true, &[0]);
    fixture.host.shared.probe = Arc::clone(&probe) as Arc<dyn InstallProbe>;
    let session = SessionId::new("s1");
    let (first, second) = (reference("/Users/dev/a"), reference("/Users/dev/b"));
    let host = &fixture.host;
    let later = async {
        entered.recv().await;
        probe.installed.store(false, Ordering::SeqCst);
        host.settle_tool(&session, &second).await;
        probe.release.add_permits(1);
    };
    tokio::join!(host.settle_tool(&session, &first), later);
    {
        let facts = host.tool_facts.lock_unpoisoned();
        let fact = facts.get(&session).unwrap();
        assert_eq!(fact.workspace, second);
        assert_eq!(fact.available, Some(false));
    }
    assert!(
        !host.tool_offered(&session),
        "the earlier settle's answer did not win"
    );
}

/// A write answers only after its refresh stored a fact at least as new as the write, also when a later write lands
/// while it probes (Node's queued `applyLspPreferences` resolves after its own recompute).
#[cfg(unix)]
#[tokio::test]
async fn a_write_answers_after_its_facts_are_recomputed() {
    use std::sync::atomic::Ordering;
    let mut fixture = fixture(&[]).await;
    let (probe, mut entered) = gated_probe(false, &[1, 2]);
    fixture.host.shared.probe = Arc::clone(&probe) as Arc<dyn InstallProbe>;
    let session = SessionId::new("s1");
    let root = reference("/Users/dev/a");
    let host = &fixture.host;
    host.settle_tool(&session, &root).await;
    assert!(!host.tool_offered(&session));
    probe.installed.store(true, Ordering::SeqCst);
    let first = async {
        host.set_preferences(patch(Some(true), &[])).await.unwrap();
        let offered = host.tool_offered(&session);
        // Lets the second write's refresh go on.
        probe.release.add_permits(1);
        offered
    };
    let second = async {
        assert_eq!(entered.recv().await, Some(1), "the first write probes");
        let write = host.set_preferences(patch(Some(true), &[]));
        let release_first = async {
            assert_eq!(entered.recv().await, Some(2), "the second write probes");
            probe.release.add_permits(1);
        };
        let (written, ()) = tokio::join!(write, release_first);
        written.unwrap();
    };
    let (offered, ()) = tokio::join!(first, second);
    assert!(
        offered,
        "the first write answered before its facts were recomputed"
    );
    assert!(host.tool_offered(&session));
}

#[cfg(unix)]
#[tokio::test]
async fn a_workspace_without_declared_servers_is_not_offered_and_has_no_server_for_a_file() {
    let fixture = fixture(&[(
        "/Users/dev/a/zcode.json",
        json!({"plugins": {"enabledPlugins": {"typescript-lsp@zcode-plugins-official": false}}}),
    )])
    .await;
    install(&fixture.bin, "typescript-language-server");
    let session = SessionId::new("s1");
    let root = reference("/Users/dev/a");
    fixture.host.settle_tool(&session, &root).await;
    assert!(!fixture.host.tool_offered(&session));
    let error = fixture
        .host
        .query(
            &session,
            &root,
            rust_cli_kernel_api::lsp::LspQuery {
                operation: rust_cli_kernel_api::lsp::LspOperation::Hover,
                file_path: "/Users/dev/a/x.ts".to_owned(),
                line: Some(1.0),
                character: Some(1.0),
                symbol: None,
                query: None,
                include_declaration: None,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        (
            "lsp_no_server_for_file",
            "No language server is configured for hover on this file type"
        )
    );
}

/// A store whose every session is listed under one workspace key (Node `workspaceID ?? directory`).
struct KeyStore(&'static str);

#[async_trait::async_trait]
impl StoreQueries for KeyStore {
    async fn metering(
        &self,
        _session: &SessionId,
    ) -> Result<
        rust_cli_kernel_api::metering::SessionMetering,
        rust_cli_kernel_api::store::StoreError,
    > {
        unreachable!()
    }

    async fn request_stats(
        &self,
        _session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::RequestStats, rust_cli_kernel_api::store::StoreError>
    {
        unreachable!()
    }

    async fn activity(
        &self,
        _query: rust_cli_kernel_api::metering::ActivityQuery,
    ) -> Result<rust_cli_kernel_api::metering::ActivityStats, rust_cli_kernel_api::store::StoreError>
    {
        unreachable!()
    }

    async fn put_record(
        &self,
        _session: &SessionId,
        _record: &rust_cli_kernel_api::store::FrontendRecord,
    ) -> Result<(), rust_cli_kernel_api::store::StoreError> {
        unreachable!()
    }

    async fn records(
        &self,
        _session: &SessionId,
        _kind: &str,
    ) -> Result<
        Vec<rust_cli_kernel_api::store::FrontendRecord>,
        rust_cli_kernel_api::store::StoreError,
    > {
        unreachable!()
    }

    async fn session_workspace_key(
        &self,
        _session: &SessionId,
    ) -> Result<Option<String>, rust_cli_kernel_api::store::StoreError> {
        Ok(Some(self.0.to_owned()))
    }
}

fn hover(file_path: &str) -> rust_cli_kernel_api::lsp::LspQuery {
    rust_cli_kernel_api::lsp::LspQuery {
        operation: rust_cli_kernel_api::lsp::LspOperation::Hover,
        file_path: file_path.to_owned(),
        line: Some(1.0),
        character: Some(1.0),
        symbol: None,
        query: None,
        include_declaration: None,
    }
}

/// Node `create-app.ts` passes no servers for a remote workspace identity, so its runtime has no `LspService`: the
/// tool is not offered and a query finds no server, even with one installed on this machine.
#[cfg(unix)]
#[tokio::test]
async fn a_remote_workspace_identity_has_no_language_servers() {
    for identity in [
        "remote:ssh:host:22:dev:/Users/dev/a",
        "remote:server:srv-1:/Users/dev/a",
    ] {
        let fixture = fixture_with(&[], Some(Arc::new(KeyStore(identity)))).await;
        install(&fixture.bin, "typescript-language-server");
        let session = SessionId::new("s1");
        let root = reference("/Users/dev/a");
        fixture.host.settle_tool(&session, &root).await;
        assert!(!fixture.host.tool_offered(&session), "{identity}");
        let error = fixture
            .host
            .query(
                &session,
                &root,
                hover("/Users/dev/a/x.ts"),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "lsp_no_server_for_file", "{identity}");
    }
}

/// specs/incognito-session.md "plugins": plugin discovery yields no LSP servers for an incognito session without
/// plugins, so it is not offered the tool, a query finds no server and an edit starts nothing. An incognito session
/// that keeps plugins keeps its servers.
#[cfg(unix)]
#[tokio::test]
async fn an_incognito_session_without_plugins_has_no_language_servers() {
    use rust_cli_kernel_api::incognito::{IncognitoProfile, IncognitoProfiles};
    let mut fixture = fixture(&[]).await;
    install(&fixture.bin, "typescript-language-server");
    let profiles = IncognitoProfiles::default();
    let (bare, kept) = (SessionId::new("bare"), SessionId::new("kept"));
    profiles.record(&bare, Some(IncognitoProfile::LOCKDOWN));
    profiles.record(
        &kept,
        Some(IncognitoProfile {
            plugins: true,
            ..IncognitoProfile::LOCKDOWN
        }),
    );
    fixture.host.set_incognito(profiles);
    let root = reference("/Users/dev/a");

    fixture.host.settle_tool(&bare, &root).await;
    assert!(!fixture.host.tool_offered(&bare));
    let error = fixture
        .host
        .query(
            &bare,
            &root,
            hover("/Users/dev/a/x.ts"),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "lsp_no_server_for_file");
    fixture
        .host
        .file_mutated(
            &bare,
            &root,
            FileMutation {
                path: "/Users/dev/a/x.ts".to_owned(),
                kind: rust_cli_kernel_api::lsp::FileMutationKind::Created,
                content: Some("let x = 1;\n".to_owned()),
                changed_range: None,
            },
        )
        .await;
    let runtime = fixture
        .host
        .sessions
        .lock_unpoisoned()
        .get(&bare)
        .and_then(|slot| slot.1.get().cloned())
        .flatten();
    assert!(
        runtime.is_none(),
        "the session has no language-server runtime"
    );
    assert!(fixture.launched.try_recv().is_err(), "no server started");

    fixture.host.settle_tool(&kept, &root).await;
    assert!(fixture.host.tool_offered(&kept));
}

/// A local identity (here a malformed remote one, which Node's parser rejects) keeps the servers.
#[cfg(unix)]
#[tokio::test]
async fn a_local_workspace_identity_keeps_its_language_servers() {
    let fixture = fixture_with(&[], Some(Arc::new(KeyStore("remote:ssh:host:22:dev:rel")))).await;
    install(&fixture.bin, "typescript-language-server");
    let session = SessionId::new("s1");
    fixture
        .host
        .settle_tool(&session, &reference("/Users/dev/a"))
        .await;
    assert!(fixture.host.tool_offered(&session));
}

/// The host serves its own machine only: a workspace in another environment gets no runtime.
#[cfg(unix)]
#[tokio::test]
async fn a_workspace_in_another_environment_has_no_language_servers() {
    let fixture = fixture(&[]).await;
    install(&fixture.bin, "typescript-language-server");
    let session = SessionId::new("s1");
    let root = WorkspaceRef {
        environment: EnvironmentId::new("ssh:host"),
        root: EnvPath::new("/Users/dev/a"),
    };
    fixture.host.settle_tool(&session, &root).await;
    assert!(!fixture.host.tool_offered(&session));
    let error = fixture
        .host
        .query(
            &session,
            &root,
            hover("/Users/dev/a/x.ts"),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "lsp_no_server_for_file");
}

/// specs/fork-rust-lsp.md "Plain CLI runs", acceptance 1: `--plugin-dir` entries are the session plugins the host
/// loads, so a server a `--plugin-dir` plugin declares is declared for the run.
#[cfg(unix)]
#[tokio::test]
async fn a_plugin_dir_flag_declares_its_server() {
    let without = fixture(&[]).await;
    assert!(
        !without
            .host
            .servers("/Users/dev/a")
            .await
            .iter()
            .any(|server| server.id == "kit@inline/vue")
    );
    let with = fixture_cli(
        &[],
        false,
        None,
        Cli {
            session_dirs: vec![EnvPath::new(KIT)],
            ..Cli::default()
        },
    )
    .await;
    let servers = with.host.servers("/Users/dev/a").await;
    let kit = servers
        .iter()
        .find(|server| server.id == "kit@inline/vue")
        .unwrap_or_else(|| panic!("{servers:?}"));
    // The option the user config gives the plugin reaches the template, as for a session.
    assert_eq!(kit.args, ["--fast"]);
}

/// Acceptance 1: the `--settings` layer feeds the plugin view the host reads.
#[cfg(unix)]
#[tokio::test]
async fn a_settings_flag_declares_its_plugins() {
    let flag = json!({"plugins": {"dirs": [KIT]}});
    let with = fixture_cli(
        &[],
        false,
        None,
        Cli {
            flag: flag.as_object().cloned(),
            ..Cli::default()
        },
    )
    .await;
    assert!(
        with.host
            .servers("/Users/dev/a")
            .await
            .iter()
            .any(|server| server.id == "kit@inline/vue")
    );
    let without = fixture(&[]).await;
    assert!(
        !without
            .host
            .servers("/Users/dev/a")
            .await
            .iter()
            .any(|server| server.id == "kit@inline/vue")
    );
}

fn inputs_for_build() -> HostInputs {
    let (launcher, _launched) = fake_launcher();
    let home = std::env::temp_dir();
    HostInputs {
        files: Arc::new(MemoryEnvironment::new(EnvFacts {
            cwd: EnvPath::new("/w"),
            platform: "darwin".to_owned(),
            os_version: "Darwin".to_owned(),
            shell: "zsh".to_owned(),
            is_git_repo: false,
            home: Some(EnvPath::new("/h")),
            uid: None,
        })),
        environment: EnvironmentId::new("local"),
        paths: StoragePaths::resolve(&Default::default(), &home, &home),
        process_env: EnvSnapshot::from(Vec::new()),
        view_host: false,
        preferences: home.join("fork_lsp_preferences.json"),
        launcher,
        store: None,
        session_dirs: Vec::new(),
        flag: None,
    }
}

/// Acceptance 2: only a local primary env gets a host.
#[test]
fn only_a_local_primary_builds_a_host() {
    assert!(Host::for_primary(true, inputs_for_build()).is_some());
    assert!(Host::for_primary(false, inputs_for_build()).is_none());
}

/// Acceptance 3: `shutdown` stops every running server gracefully, and a second call is harmless.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_stops_every_server_gracefully() {
    let mut fixture = fixture(&[]).await;
    install(&fixture.bin, "typescript-language-server");
    let session = SessionId::new("s1");
    let root = reference("/Users/dev/a");
    let here = workspace("/Users/dev/a");
    fixture
        .host
        .prewarm(&session, &root, "/Users/dev/a/x.ts")
        .await;
    let mut process = fixture.launched.recv().await.unwrap();
    process.initialize(json!({})).await;
    for _ in 0..500 {
        if state_of(&fixture.host, &here).await.0 == "ready" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert_eq!(state_of(&fixture.host, &here).await.0, "ready");
    let stop = fixture.host.shutdown();
    let server = async {
        let shutdown = process.expect("shutdown").await;
        process.reply(&shutdown, serde_json::Value::Null).await;
        process.expect("exit").await;
        process.exit("exited (code 0, signal none)");
    };
    tokio::join!(stop, server);
    assert_eq!(state_of(&fixture.host, &here).await.0, "stopped");
    fixture.host.shutdown().await;
    fixture.host.session_closed(&session);
}
