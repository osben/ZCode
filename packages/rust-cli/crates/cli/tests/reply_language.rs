//! Fork: the agent reply language of the desktop app-server (specs/fork-rust-reply-language.md) through a real
//! `zcode-rs app-server --stdio` process and a recorded model endpoint. The Host answers the agent's
//! `session/readReplyLanguage`; the request the model gets carries Node's `# Language` reminder (or none), and the session
//! title request is asked in the announced language.
#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "integration test: temporary directories, a real process, its standard output"
)]

mod sse;
mod system_env;

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use system_env::KeepSystem as _;

use rust_cli_base::models::GLM_5_3;
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(60);
const TITLE_RULE: &str = "- Use the user's primary language.";

/// What the Host answers to `session/readReplyLanguage`.
#[derive(Clone)]
enum Answer {
    Result(Value),
    Error(i64),
}

struct Run {
    /// The text of the first main request's messages.
    messages: String,
    /// The `params` of every `session/readReplyLanguage` the agent sent, and the session it created.
    asked: Vec<Value>,
    session: String,
    /// The system text of the title request, when one arrived.
    title: Option<String>,
}

fn run(answer: Answer) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let (home, work) = (base.join("home"), base.join("work"));
    std::fs::create_dir_all(work.join(".git")).unwrap();
    std::fs::create_dir_all(home.join(".zcode/cli")).unwrap();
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
    let mut asked = Vec::new();
    let mut next = 0;
    let mut send = |stdin: &mut std::process::ChildStdin, method: &str, params: Value| -> u64 {
        next += 1;
        let request = json!({"jsonrpc": "2.0", "id": next, "method": method, "params": params});
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
        next
    };
    // Answers every request the agent sends to the Host.
    let mut answer_host = |stdin: &mut std::process::ChildStdin, frame: &Value| {
        if frame.get("id").is_none() {
            return;
        }
        let reply = match frame["method"].as_str() {
            Some("session/requestRuntimePreferences") => {
                Some(json!({"jsonrpc": "2.0", "id": frame["id"],
                    "result": {"nativeSearchEnhancementsEnabled": false}}))
            }
            Some("session/readReplyLanguage") => {
                asked.push(frame["params"].clone());
                Some(match &answer {
                    Answer::Result(result) => {
                        json!({"jsonrpc": "2.0", "id": frame["id"], "result": result})
                    }
                    Answer::Error(code) => json!({"jsonrpc": "2.0", "id": frame["id"],
                        "error": {"code": code, "message": "no"}}),
                })
            }
            _ => None,
        };
        if let Some(reply) = reply {
            writeln!(stdin, "{reply}").unwrap();
            stdin.flush().unwrap();
        }
    };
    let id = send(
        &mut stdin,
        "v4/command",
        json!({"commandId": "c-create", "clientId": "k", "sessionId": null, "type": "createSession",
            "issuedAt": 1, "payload": {"workspaceId": work.to_str().unwrap()}}),
    );
    let reply = pump(&frames, &mut stdin, &mut answer_host, &|frame| {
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
    pump(&frames, &mut stdin, &mut answer_host, &|frame| {
        frame["id"] == id && frame.get("method").is_none()
    });
    // The turn's model request arrives at the endpoint, then the title request after the turn; keep answering the Host.
    let title = |model: &sse::Fixture| {
        model.side_requests().iter().find_map(|body| {
            let system = text_of(&body["system"]);
            system
                .contains("Generate a concise title")
                .then_some(system)
        })
    };
    let deadline = Instant::now() + WAIT;
    while model.main_requests().is_empty() {
        assert!(Instant::now() < deadline, "the model was never asked");
        while let Ok(line) = frames.recv_timeout(Duration::from_millis(50)) {
            answer_host(&mut stdin, &serde_json::from_str(&line).unwrap());
        }
    }
    // The title is a side request after the turn completed; a few seconds are enough when the agent sends one.
    let title_deadline = Instant::now() + Duration::from_secs(10);
    while title(&model).is_none() && Instant::now() < title_deadline {
        while let Ok(line) = frames.recv_timeout(Duration::from_millis(50)) {
            answer_host(&mut stdin, &serde_json::from_str(&line).unwrap());
        }
    }
    let body = model.main_requests().remove(0);
    let title = title(&model);
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    Run {
        messages: text_of(&body["messages"]),
        asked,
        session,
        title,
    }
}

/// Reads frames, answering the Host's requests, until `done` matches.
fn pump(
    frames: &mpsc::Receiver<String>,
    stdin: &mut std::process::ChildStdin,
    answer_host: &mut dyn FnMut(&mut std::process::ChildStdin, &Value),
    done: &dyn Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = frames.recv_timeout(left).unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        answer_host(stdin, &frame);
        if done(&frame) {
            return frame;
        }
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

#[test]
fn a_language_from_the_host_reaches_the_model_and_the_title() {
    let run = run(Answer::Result(json!({"language": "  日本語 "})));
    assert!(
        run.messages.contains("# Language\nAlways respond in 日本語. Use 日本語 for all explanations, comments, and communications with the user."),
        "{}",
        run.messages
    );
    assert!(!run.asked.is_empty(), "the agent asked the Host");
    assert!(
        run.asked
            .iter()
            .all(|params| *params == json!({"sessionId": run.session})),
        "{:?}",
        run.asked
    );
    let title = run.title.expect("the title request arrived");
    assert!(
        title.contains("- Write the title in 日本語. Keep technical terms and code identifiers in their original form."),
        "{title}"
    );
    assert!(!title.contains(TITLE_RULE));
}

#[test]
fn no_setting_sends_no_reminder_and_keeps_the_title_rule() {
    let run = run(Answer::Result(json!({"language": null})));
    assert!(!run.messages.contains("# Language"), "{}", run.messages);
    assert!(!run.asked.is_empty(), "the agent asked the Host");
    let title = run.title.expect("the title request arrived");
    assert!(title.contains(TITLE_RULE), "{title}");
}

/// Node's reader throws on every error and core skips the announcement: the turn still runs, without the reminder.
#[test]
fn a_failed_read_skips_the_reminder_and_the_turn_runs() {
    for answer in [
        Answer::Error(-32601),
        Answer::Result(json!({"language": "   "})),
    ] {
        let run = run(answer);
        assert!(!run.messages.contains("# Language"), "{}", run.messages);
        assert!(!run.asked.is_empty());
    }
}
