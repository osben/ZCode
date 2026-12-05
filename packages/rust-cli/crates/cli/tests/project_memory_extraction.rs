//! Fork: the project memory extraction (specs/fork-rust-project-memory.md, slice 4) through a real `zcode-rs app-server --stdio`
//! process and a recorded model endpoint. These are the scenarios of `apps/zcode-cli/e2e/memory` that apply to the app-server,
//! and the desktop `conversation-session-memory` turn C: the model's reply to the main turn, then the extraction's requests (a
//! write of a new fact with a read of the index, an edit of the index, "Nothing to save."), which the endpoint answers as plain
//! JSON like Node's `generateText`.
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
const MARKER: &str = "You are now acting as the memory extraction subagent";
const INDEX_LINE: &str =
    "- [Database test policy](database-test-policy.md) - integration tests use isolated databases";
const NEW_LINE: &str =
    "- [Deployment approval policy](deployment-approval-policy.md) - staging approval required";
const FACT: &str = "---\nname: deployment-approval-policy\ndescription: Deployments need approval\nmetadata:\n  type: project\n---\n\nStaging deployments need approval.";

/// A non-streaming Anthropic reply with the given content blocks.
fn message(blocks: &[Value], stop: &str) -> String {
    json!({"id": "msg_extract", "type": "message", "role": "assistant", "model": "m",
        "content": blocks, "stop_reason": stop, "usage": {"input_tokens": 1, "output_tokens": 1}})
    .to_string()
}

fn tool(id: &str, name: &str, input: &Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

struct World {
    _dir: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
    root: PathBuf,
}

impl World {
    fn new() -> Self {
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
        std::fs::write(root.join("MEMORY.md"), format!("{INDEX_LINE}\n")).unwrap();
        std::fs::write(
            root.join("database-test-policy.md"),
            "---\nname: database-test-policy\ndescription: Use the real database in tests\nmetadata:\n  type: feedback\n---\n\nbody",
        )
        .unwrap();
        Self {
            _dir: dir,
            home,
            work,
            root,
        }
    }

    fn index(&self) -> String {
        std::fs::read_to_string(self.root.join("MEMORY.md")).unwrap()
    }
}

struct App {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    frames: mpsc::Receiver<String>,
    host: Value,
    next: u64,
}

impl App {
    fn start(world: &World, model_url: &str, mut host: Value) -> Self {
        host["nativeSearchEnhancementsEnabled"] = json!(false);
        let mut child = rust_cli_proc::std_command(env!("CARGO_BIN_EXE_zcode-rs"))
            .args(["app-server", "--stdio"])
            .current_dir(&world.work)
            .env_clear()
            .keep_system()
            .env("HOME", &world.home)
            .env("USERPROFILE", &world.home)
            .env("PATH", "/usr/bin:/bin")
            .env("ZCODE_DATA_BASE_DIR", &world.home)
            .env("ZCODE_MODEL_BASE_URL", model_url)
            .env("ZCODE_API_KEY", "test-key")
            .env("ZCODE_MODEL", GLM_5_3)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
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
        Self {
            child,
            stdin,
            frames,
            host,
            next: 0,
        }
    }

    fn send(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let request =
            json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params});
        writeln!(self.stdin, "{request}").unwrap();
        self.stdin.flush().unwrap();
        self.next
    }

    /// Answers the agent's requests to the Host; returns the frame.
    fn read(&mut self, wait: Duration) -> Option<Value> {
        let line = self.frames.recv_timeout(wait).ok()?;
        let frame: Value = serde_json::from_str(&line).unwrap();
        if frame["method"] == "session/requestRuntimePreferences" && frame.get("id").is_some() {
            let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": self.host});
            writeln!(self.stdin, "{reply}").unwrap();
            self.stdin.flush().unwrap();
        }
        // No reply language is set (specs/fork-rust-reply-language.md); without an answer each collection waits 2 s.
        if frame["method"] == "session/readReplyLanguage" && frame.get("id").is_some() {
            let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"language": null}});
            writeln!(self.stdin, "{reply}").unwrap();
            self.stdin.flush().unwrap();
        }
        Some(frame)
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params);
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = self.read(left).unwrap();
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
        }
    }

    fn create(&mut self, work: &Path) -> String {
        let reply = self.call(
            "v4/command",
            json!({"commandId": format!("c-create-{}", self.next), "clientId": "k", "sessionId": null, "type": "createSession",
                "issuedAt": 1, "payload": {"workspaceId": work.to_str().unwrap()}}),
        );
        reply["result"]["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn say(&mut self, session: &str, text: &str) {
        let id = format!("c-send-{}", self.next);
        self.call(
            "v4/command",
            json!({"commandId": id, "clientId": "k", "sessionId": session, "type": "sendText",
                "issuedAt": 1, "payload": {"text": text}}),
        );
    }

    /// Keeps answering the Host until `done` holds.
    fn until(&mut self, what: &str, done: &mut dyn FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            let _ = self.read(Duration::from_millis(50));
        }
    }

    /// Keeps answering the Host for `span`.
    fn drain(&mut self, span: Duration) {
        let end = Instant::now() + span;
        while Instant::now() < end {
            let _ = self.read(Duration::from_millis(50));
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn contains_extraction(request: &Value) -> bool {
    request.to_string().contains(MARKER)
}

/// The script of one successful extraction.
fn extraction_script(root: &Path) -> Vec<sse::Reply> {
    let fact = root.join("deployment-approval-policy.md");
    let index = root.join("MEMORY.md");
    vec![
        sse::Reply::Fixed(message(
            &[
                tool(
                    "toolu_fact",
                    "Write",
                    &json!({"file_path": fact, "content": FACT}),
                ),
                tool("toolu_index_read", "Read", &json!({"file_path": index})),
            ],
            "tool_use",
        )),
        sse::Reply::Fixed(message(
            &[tool(
                "toolu_index_edit",
                "Edit",
                &json!({"file_path": index, "old_string": INDEX_LINE,
                    "new_string": format!("{INDEX_LINE}\n{NEW_LINE}")}),
            )],
            "tool_use",
        )),
        sse::Reply::Fixed(message(
            &[json!({"type": "text", "text": "Nothing to save."})],
            "end_turn",
        )),
    ]
}

fn replies(first: &str, rest: Vec<sse::Reply>) -> Vec<sse::Reply> {
    std::iter::once(sse::Reply::Fixed(sse::text_reply(first)))
        .chain(rest)
        .collect()
}

const ON: fn() -> Value = || json!({"memoryEnabled": true});

#[test]
fn a_successful_turn_extracts_a_fact_and_a_pointer_and_the_next_session_reads_them() {
    let world = World::new();
    let model = sse::serve_with(replies("Noted.", extraction_script(&world.root)));
    let mut app = App::start(&world, &model.url, ON());
    let session = app.create(&world.work);
    app.say(
        &session,
        "E2E_EXTRACTION remember that staging deployments need approval",
    );
    let fact = world.root.join("deployment-approval-policy.md");
    let requests = &model.requests;
    app.until("the three extraction requests", &mut || {
        requests.lock().unwrap().len() >= 4 && world.index().contains(NEW_LINE)
    });
    app.drain(Duration::from_millis(300));
    let requests = model.main_requests();
    assert_eq!(
        requests.len(),
        4,
        "one main request and three extraction requests"
    );
    // The main request is Main's own: no extraction text in it.
    assert!(!contains_extraction(&requests[0]));
    // The three extraction requests carry the prompt, are not streamed, and share Main's system and catalog without ToolSearch.
    for request in &requests[1..] {
        assert!(contains_extraction(request));
        assert_ne!(request["stream"], json!(true), "non-streaming");
        assert!(request["system"].to_string().contains("# Memory\\n"));
        let names: Vec<_> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"Write") && !names.contains(&"ToolSearch"),
            "{names:?}"
        );
    }
    let first_prompt = requests[1]["messages"].to_string();
    assert!(first_prompt.contains("## Existing memory files"));
    assert!(first_prompt.contains("- [feedback] database-test-policy.md ("));
    assert!(first_prompt.contains("Analyze the most recent ~2 messages"));
    assert!(
        requests[2].to_string().contains("toolu_fact")
            && requests[3].to_string().contains("toolu_index_edit")
    );
    // The fact carries the stamp of the session, the index the old line and the new pointer.
    let written = std::fs::read_to_string(&fact).unwrap();
    assert!(
        written.contains("node_type: memory")
            && written.contains(&format!("originSessionId: {session}")),
        "{written}"
    );
    assert_eq!(world.index(), format!("{INDEX_LINE}\n{NEW_LINE}\n"));
    // The extraction's requests are not in the model trace, Main's is.
    let trace = trace_text(&world.home);
    assert!(
        !trace.contains(MARKER),
        "an extraction request was recorded"
    );
    assert!(trace.contains("E2E_EXTRACTION"));
    drop(app);

    // A new session reads the new pointer in its index; its own request has no extraction in it.
    let next = sse::serve(vec![sse::text_reply("ok")]);
    let mut app = App::start(&world, &next.url, ON());
    let session = app.create(&world.work);
    app.say(&session, "E2E_EXTRACTED_DEFAULT check");
    let next_requests = &next.requests;
    app.until("the main request", &mut || {
        !next_requests.lock().unwrap().is_empty()
    });
    let body = next.main_requests()[0].to_string();
    assert!(
        body.contains("Deployment approval policy"),
        "the pointer is in the index"
    );
    assert!(!body.contains(MARKER));
}

/// The text of every model trace file under the home.
fn trace_text(home: &Path) -> String {
    fn walk(dir: &Path, out: &mut String) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                out.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    let mut out = String::new();
    walk(home, &mut out);
    out
}

#[test]
fn two_sessions_of_one_project_extract_on_their_own_cursors_and_see_each_others_files() {
    let world = World::new();
    // Session one extracts, session two extracts with the first one's fact in its manifest and only "Nothing to save.".
    let mut script = replies("Noted.", extraction_script(&world.root));
    script.push(sse::Reply::Fixed(sse::text_reply("Second.")));
    script.push(sse::Reply::Fixed(message(
        &[json!({"type": "text", "text": "Nothing to save."})],
        "end_turn",
    )));
    let model = sse::serve_with(script);
    let mut app = App::start(&world, &model.url, ON());
    let one = app.create(&world.work);
    app.say(&one, "remember that staging deployments need approval");
    let requests = &model.requests;
    app.until("the first extraction", &mut || {
        requests.lock().unwrap().len() >= 4 && world.index().contains(NEW_LINE)
    });
    app.drain(Duration::from_millis(300));
    let two = app.create(&world.work);
    assert_ne!(one, two);
    app.say(&two, "remember that releases happen on thursdays");
    app.until("the second extraction", &mut || {
        requests.lock().unwrap().len() >= 6
    });
    let requests = model.main_requests();
    let second = requests[5]["messages"].to_string();
    assert!(contains_extraction(&requests[5]));
    // Its own count (a user message and its reply), not the first session's history; the first session's fact is listed.
    assert!(
        second.contains("Analyze the most recent ~2 messages"),
        "{second}"
    );
    assert!(second.contains("deployment-approval-policy.md ("));
    // The second session's history holds nothing of the first one's extraction.
    assert!(!requests[4].to_string().contains(MARKER));
}

#[test]
fn a_close_during_a_blocked_extraction_request_ends_it_and_a_late_reply_writes_nothing() {
    let world = World::new();
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let late = world.root.join("late.md");
    let late_write = message(
        &[tool(
            "toolu_late",
            "Write",
            &json!({"file_path": late, "content": FACT}),
        )],
        "tool_use",
    );
    let script = vec![
        sse::Reply::Fixed(sse::text_reply("Noted.")),
        sse::Reply::From(Box::new(move |_| {
            let _ = entered_tx.send(());
            let _ = released.recv_timeout(Duration::from_secs(30));
            late_write.clone()
        })),
    ];
    let model = sse::serve_with(script);
    let mut app = App::start(&world, &model.url, ON());
    let session = app.create(&world.work);
    app.say(&session, "remember that staging deployments need approval");
    app.until("the extraction request to arrive", &mut || {
        entered.try_recv().is_ok()
    });
    // The request is blocked at the endpoint: the close must not wait for it.
    let closed = app.call("session/lifecycle/stop", json!({"sessionId": session}));
    assert!(closed.get("error").is_none(), "{closed}");
    let _ = release.send(());
    app.drain(Duration::from_millis(800));
    assert!(!late.exists(), "a reply after the close wrote a file");
}

#[test]
fn the_switch_off_and_a_two_word_turn_extract_nothing() {
    for (host, text) in [
        (
            json!({"memoryEnabled": false}),
            "remember that staging deployments need approval",
        ),
        (ON(), "two words"),
    ] {
        let world = World::new();
        let model = sse::serve_with(replies("Noted.", extraction_script(&world.root)));
        let mut app = App::start(&world, &model.url, host);
        let session = app.create(&world.work);
        app.say(&session, text);
        let requests = &model.requests;
        app.until("the main request", &mut || {
            !requests.lock().unwrap().is_empty()
        });
        app.drain(Duration::from_millis(1500));
        assert_eq!(model.main_requests().len(), 1, "{text}");
        assert!(!world.root.join("deployment-approval-policy.md").exists());
    }
}

/// Main's `cd sub` moves its shell directory. The agent's relative paths resolve against that directory when the extraction was
/// scheduled, in the policy and in the tool alike (Node `runtime.workingDirectory`), so a path that reaches the memory root from
/// the workspace root reaches nothing of it from `sub`, and the write is refused instead of landing outside the root.
#[test]
fn a_relative_path_resolves_against_the_directory_main_had_when_the_extraction_was_scheduled() {
    let world = World::new();
    std::fs::create_dir_all(world.work.join("sub")).unwrap();
    let base = world.work.parent().unwrap();
    // From the workspace root this names `<root>/stray.md`; from `sub` it names `<work>/home/...`, which is outside the root.
    let relative = format!(
        "../{}/stray.md",
        world.root.strip_prefix(base).unwrap().display()
    );
    let script = vec![
        sse::Reply::Fixed(sse::tools_reply(&[sse::tool_block(
            0,
            "toolu_cd",
            "Bash",
            r#"{"command":"cd sub"}"#,
        )])),
        sse::Reply::Fixed(sse::text_reply("Moved.")),
        sse::Reply::Fixed(message(
            &[tool(
                "toolu_stray",
                "Write",
                &json!({"file_path": relative, "content": FACT}),
            )],
            "tool_use",
        )),
        sse::Reply::Fixed(message(
            &[json!({"type": "text", "text": "Nothing to save."})],
            "end_turn",
        )),
    ];
    let model = sse::serve_with(script);
    let mut app = App::start(&world, &model.url, ON());
    let session = app.create(&world.work);
    app.say(&session, "please move into the sub folder now");
    let requests = &model.requests;
    app.until("the two extraction requests", &mut || {
        requests.lock().unwrap().len() >= 4
    });
    app.drain(Duration::from_millis(500));
    let requests = model.main_requests();
    assert_eq!(
        requests.len(),
        4,
        "two main requests, two extraction requests"
    );
    assert!(contains_extraction(&requests[2]));
    let refusal = requests[3].to_string();
    assert!(
        refusal.contains("toolu_stray") && refusal.contains("Edit/Write within"),
        "the write was refused: {refusal}"
    );
    assert!(!world.root.join("stray.md").exists());
    assert!(
        !world.work.join("home").exists(),
        "nothing landed under the workspace"
    );
}
