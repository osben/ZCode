//! Fork: the project memory prompt of the desktop app-server (specs/fork-rust-project-memory.md, slice 2) through a real
//! `zcode-rs app-server --stdio` process and a recorded model endpoint. The Host answers the agent's
//! `session/requestRuntimePreferences` with its memory switch; the request the model gets carries Node's `# Memory`
//! section, the notes section and the index (or none of them with the switch off).
#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "integration test: temporary directories, a real process, its standard output"
)]

mod sse;
mod system_env;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use system_env::KeepSystem as _;

use rust_cli_base::models::GLM_5_3;
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(60);
const INDEX: &str =
    "- [Database test policy](database-test-policy.md) \u{2014} use the real database";

struct Run {
    root: PathBuf,
    system: String,
    messages: String,
}

/// One session, one turn. `host` is what the Host answers to the preferences request.
fn run(mut host: Value) -> Run {
    // The preferences reply the schema requires; the tool-search mode is read from the same answer.
    host["nativeSearchEnhancementsEnabled"] = json!(false);
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let (home, work) = (base.join("home"), base.join("work"));
    std::fs::create_dir_all(work.join(".git")).unwrap();
    std::fs::create_dir_all(home.join(".zcode/cli")).unwrap();
    let root = rust_cli_memory::ProjectMemoryRoot::resolve(
        &home.join(".zcode/cli"),
        None,
        work.to_str().unwrap(),
        false,
    )
    .dir()
    .to_path_buf();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("MEMORY.md"), format!("{INDEX}\n")).unwrap();
    let model = sse::serve(vec![sse::text_reply("done")]);
    let mut child = rust_cli_proc::std_command(env!("CARGO_BIN_EXE_zcode-rs"))
        .args(["app-server", "--stdio"])
        .current_dir(&work)
        .env_clear()
        .keep_system()
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("PATH", "/usr/bin:/bin")
        .env("ZCODE_DATA_BASE_DIR", &home)
        .env("ZCODE_MODEL_BASE_URL", &model.url)
        .env("ZCODE_API_KEY", "test-key")
        .env("ZCODE_MODEL", GLM_5_3)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (lines, frames) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let mut next = 0;
    let mut send = |stdin: &mut std::process::ChildStdin, method: &str, params: Value| -> u64 {
        next += 1;
        let request = json!({"jsonrpc": "2.0", "id": next, "method": method, "params": params});
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
        next
    };
    // Answers every request the agent sends to the Host while the caller waits for `done`.
    let pump = |stdin: &mut std::process::ChildStdin, done: &dyn Fn(&Value) -> bool| -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = frames.recv_timeout(left).unwrap();
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["method"] == "session/requestRuntimePreferences" && frame.get("id").is_some() {
                let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": host});
                writeln!(stdin, "{reply}").unwrap();
                stdin.flush().unwrap();
            }
            // No reply language is set (specs/fork-rust-reply-language.md); without an answer each collection waits 2 s.
            if frame["method"] == "session/readReplyLanguage" && frame.get("id").is_some() {
                let reply =
                    json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"language": null}});
                writeln!(stdin, "{reply}").unwrap();
                stdin.flush().unwrap();
            }
            if done(&frame) {
                return frame;
            }
        }
    };

    let id = send(
        &mut stdin,
        "v4/command",
        json!({"commandId": "c-create", "clientId": "k", "sessionId": null, "type": "createSession",
            "issuedAt": 1, "payload": {"workspaceId": work.to_str().unwrap()}}),
    );
    let reply = pump(&mut stdin, &|frame| {
        frame["id"] == id && frame.get("method").is_none()
    });
    let session = reply["result"]["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let id = send(
        &mut stdin,
        "v4/command",
        json!({"commandId": "c-send", "clientId": "k", "sessionId": session, "type": "sendText",
            "issuedAt": 1, "payload": {"text": "write a plan for the release"}}),
    );
    pump(&mut stdin, &|frame| {
        frame["id"] == id && frame.get("method").is_none()
    });
    // The turn's model request arrives at the endpoint; keep answering the Host's requests until it has.
    let deadline = Instant::now() + WAIT;
    while model.main_requests().is_empty() {
        assert!(Instant::now() < deadline, "the model was never asked");
        while let Ok(line) = frames.recv_timeout(Duration::from_millis(50)) {
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["method"] == "session/requestRuntimePreferences" && frame.get("id").is_some() {
                let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": host});
                writeln!(stdin, "{reply}").unwrap();
                stdin.flush().unwrap();
            }
            if frame["method"] == "session/readReplyLanguage" && frame.get("id").is_some() {
                let reply =
                    json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"language": null}});
                writeln!(stdin, "{reply}").unwrap();
                stdin.flush().unwrap();
            }
        }
    }
    let body = model.main_requests().remove(0);
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    Run {
        root,
        system: text_of(&body["system"]),
        messages: text_of(&body["messages"]),
    }
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => format!("{text}\n"),
        Value::Array(items) => items.iter().map(text_of).collect(),
        Value::Object(map) => map.values().map(text_of).collect(),
        _ => String::new(),
    }
}

fn expected_section(root: &Path) -> String {
    format!(
        "# Memory\n\nYou have a persistent file-based memory at `{}/`.",
        root.display()
    )
}

#[test]
fn the_switch_on_sends_nodes_memory_section_notes_and_index() {
    let run = run(json!({"memoryEnabled": true}));
    assert!(
        run.system.contains(&expected_section(&run.root)),
        "{}",
        run.system
    );
    let memory = run.system.find("# Memory\n").unwrap();
    let management = run.system.find("# Context management").unwrap();
    let notes = run.system.find("# Memory, notes and feedback").unwrap();
    assert!(memory < management && management < notes);
    assert!(
        run.messages.contains(&format!(
            "Contents of {} (user's auto-memory, persists across conversations):\n\n{INDEX}",
            run.root.join("MEMORY.md").display()
        )),
        "{}",
        run.messages
    );
    assert!(!run.messages.contains("# agentsMd"));
}

#[test]
fn the_index_as_context_flag_gives_the_index_its_own_block() {
    let run = run(json!({"memoryEnabled": true, "memoryIndexAsContext": true}));
    assert!(run.system.contains(&expected_section(&run.root)));
    assert!(
        run.messages
            .contains("# Project Memory (background context)")
    );
    assert!(run.messages.contains(INDEX));
    assert!(
        !run.messages
            .contains("Codebase and user instructions are shown below.")
    );
}

#[test]
fn the_switch_off_sends_no_memory_section_or_index_but_nodes_notes_section() {
    for host in [json!({}), json!({"memoryEnabled": false})] {
        let run = run(host);
        assert!(!run.system.contains("# Memory\n"), "{}", run.system);
        assert!(!run.messages.contains("MEMORY.md"));
        // Node sends these two for every main session with the default prompt, with or without memory.
        assert!(run.system.contains("# Finishing work"), "{}", run.system);
        assert!(
            run.system.contains("# Memory, notes and feedback"),
            "{}",
            run.system
        );
    }
}
