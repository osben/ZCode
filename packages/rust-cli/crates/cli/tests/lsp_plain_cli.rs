//! Fork (specs/fork-rust-lsp.md "Plain CLI runs", acceptance 4): a real `-p` process with a plugin that declares a
//! language server. A Read starts the server, the first model request offers the `LSP` tool, and when the process has
//! exited no server process is left.
#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "integration test: prepares temporary directories, starts a local HTTP fixture and checks processes"
)]

mod sse;

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use rust_cli_base::models::GLM_5;
use serde_json::json;

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// The deferred tool listing in the request names `LSP` exactly when the runtime offers it.
fn offers_lsp(request: &serde_json::Value) -> bool {
    request.to_string().contains("LSP\\n")
}

/// `zcode -p` in `base/work` with a temporary HOME, optionally with `--plugin-dir`.
fn print_run(base: &Path, url: &str, plugin: Option<&Path>) -> std::process::Output {
    let mut command = rust_cli_proc::std_command(env!("CARGO_BIN_EXE_zcode-rs"));
    command.args(["-p", "read it", "--permission-mode", "bypassPermissions"]);
    if let Some(plugin) = plugin {
        command.arg("--plugin-dir").arg(plugin);
    }
    command
        .current_dir(base.join("work"))
        .env_clear()
        .env("HOME", base.join("home"))
        .env("USERPROFILE", base.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/bash")
        .env("ZCODE_DATA_BASE_DIR", base.join("home"))
        .env("ZCODE_MODEL_BASE_URL", url)
        .env("ZCODE_API_KEY", "test-key")
        .env("ZCODE_MODEL", GLM_5)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

#[test]
fn a_print_run_starts_the_plugin_server_offers_the_tool_and_leaves_no_process() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let (work, kit, marks) = (base.join("work"), base.join("kit"), base.join("marks"));
    std::fs::create_dir_all(work.join(".git")).unwrap();
    std::fs::create_dir_all(&marks).unwrap();
    write(&work.join("a.txt"), "alpha\n");

    // The fixture server, with the execute bit set.
    let server = base.join("lsp-shell.sh");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp-shell.sh"),
        &server,
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({"name": "fakels", "version": "1.0.0", "lspServers": {"fake": {
        "command": server, "args": [marks],
        "extensionToLanguage": {".txt": "plaintext"}, "diagnostics": false
    }}});
    write(
        &kit.join(".zcode-plugin/plugin.json"),
        &manifest.to_string(),
    );

    let read = json!({"file_path": work.join("a.txt")}).to_string();
    // The Bash call keeps the run open until the server has answered `initialize` and got `initialized`, so the exit
    // stops a ready server (a run that ends within milliseconds would kill one that is still starting).
    let wait = format!(
        "for i in $(seq 1 200); do grep -q '^initialized$' {}/methods.log 2>/dev/null && break; sleep 0.05; done",
        marks.display()
    );
    let bash = json!({"command": wait, "description": "Wait for the server"}).to_string();
    let fixture = sse::serve(vec![
        sse::tools_reply(&[sse::tool_block(0, "toolu_1", "Read", &read)]),
        sse::tools_reply(&[sse::tool_block(0, "toolu_2", "Bash", &bash)]),
        sse::text_reply("done"),
    ]);
    let output = print_run(&base, &fixture.url, Some(&kit));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The tool is offered from the first request on (the deferred tool listing names it), and a run without the
    // plugin has no server to offer it for.
    let requests = fixture.main_requests();
    assert!(
        offers_lsp(&requests[0]),
        "the first request does not offer LSP"
    );
    let plain = sse::serve(vec![sse::text_reply("done")]);
    let output = print_run(&base, &plain.url, None);
    assert!(output.status.success());
    assert!(
        !offers_lsp(&plain.main_requests()[0]),
        "a run without a declared server offers LSP"
    );

    // The Read started the server, and the run's exit stopped it gracefully: `shutdown` then `exit`, no process left.
    let pid = std::fs::read_to_string(marks.join("server.pid")).unwrap();
    let pid = pid.trim();
    let methods = std::fs::read_to_string(marks.join("methods.log")).unwrap();
    let methods: Vec<&str> = methods.lines().collect();
    assert_eq!(methods.first(), Some(&"initialize"), "{methods:?}");
    assert_eq!(&methods[methods.len() - 2..], ["shutdown", "exit"]);
    let start = Instant::now();
    while alive(pid) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "server {pid} is still running"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
