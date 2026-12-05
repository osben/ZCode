//! Fork: the write boundary of the project memory (specs/fork-rust-project-memory.md, slice 3) through a real
//! `zcode-rs app-server --stdio` process and a recorded model endpoint. With the Host's memory switch on, the model's Write of a
//! Markdown file into the project memory directory runs in default mode without a question and the file carries
//! `originSessionId`; with the switch off the same Write asks, so nothing is written.
#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "integration test: temporary directories, a real process, its standard output"
)]

mod sse;
mod system_env;

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use system_env::KeepSystem as _;

use rust_cli_base::models::GLM_5_3;
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(60);
const GRACE: Duration = Duration::from_secs(4);
const FACT: &str = "---\nname: database-test-policy\ndescription: Use the real database in tests\nmetadata:\n  type: feedback\n---\n\nIntegration tests hit a real database.";

struct Outcome {
    session: String,
    file: Option<String>,
    model_requests: usize,
}

/// One session, one turn in which the model writes `<memory root>/<name>`. `host` is the Host's preferences answer.
fn run(mut host: Value, name: &str) -> Outcome {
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
    let target: PathBuf = root.join(name);
    let write = json!({"file_path": target.to_str().unwrap(), "content": FACT}).to_string();
    let model = sse::serve(vec![
        sse::tools_reply(&[sse::tool_block(0, "toolu_write", "Write", &write)]),
        sse::text_reply("done"),
    ]);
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
    let answer = |stdin: &mut std::process::ChildStdin, frame: &Value| {
        if frame["method"] == "session/requestRuntimePreferences" && frame.get("id").is_some() {
            let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": host});
            writeln!(stdin, "{reply}").unwrap();
            stdin.flush().unwrap();
        }
        // No reply language is set (specs/fork-rust-reply-language.md); without an answer each collection waits 2 s.
        if frame["method"] == "session/readReplyLanguage" && frame.get("id").is_some() {
            let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"language": null}});
            writeln!(stdin, "{reply}").unwrap();
            stdin.flush().unwrap();
        }
    };
    let pump = |stdin: &mut std::process::ChildStdin, done: &dyn Fn(&Value) -> bool| -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = frames.recv_timeout(left).unwrap();
            let frame: Value = serde_json::from_str(&line).unwrap();
            answer(stdin, &frame);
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
            "issuedAt": 1, "payload": {"text": "remember the database policy"}}),
    );
    pump(&mut stdin, &|frame| {
        frame["id"] == id && frame.get("method").is_none()
    });
    // Keep answering the Host until the file is there, or the grace time has passed with the first request answered.
    let deadline = Instant::now() + WAIT;
    let mut first_seen: Option<Instant> = None;
    loop {
        assert!(Instant::now() < deadline, "the model was never asked");
        while let Ok(line) = frames.recv_timeout(Duration::from_millis(50)) {
            answer(&mut stdin, &serde_json::from_str(&line).unwrap());
        }
        if target.exists() && model.main_requests().len() >= 2 {
            break;
        }
        if !model.main_requests().is_empty() {
            let since = *first_seen.get_or_insert_with(Instant::now);
            if since.elapsed() > GRACE && !target.exists() {
                break;
            }
        }
    }
    let outcome = Outcome {
        session,
        file: std::fs::read_to_string(&target).ok(),
        model_requests: model.main_requests().len(),
    };
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

#[test]
fn the_switch_on_writes_a_memory_file_without_a_question_and_stamps_it() {
    let outcome = run(json!({"memoryEnabled": true}), "database-test-policy.md");
    let file = outcome.file.expect("the file was written");
    assert!(
        file.contains(&format!(
            "metadata:\n  node_type: memory\n  type: feedback\n  originSessionId: {}\n---",
            outcome.session
        )),
        "{file}"
    );
    // The model got the tool result and went on: the Write was not held at a question.
    assert_eq!(outcome.model_requests, 2);
}

#[test]
fn the_switch_off_asks_and_writes_nothing() {
    for host in [json!({}), json!({"memoryEnabled": false})] {
        let outcome = run(host, "database-test-policy.md");
        assert_eq!(outcome.file, None);
        assert_eq!(outcome.model_requests, 1);
    }
}

#[test]
fn a_file_the_rule_does_not_allow_asks_even_with_the_switch_on() {
    for name in ["notes.txt", "skills/policy.md"] {
        let outcome = run(json!({"memoryEnabled": true}), name);
        assert_eq!(outcome.file, None, "{name}");
        assert_eq!(outcome.model_requests, 1, "{name}");
    }
}
