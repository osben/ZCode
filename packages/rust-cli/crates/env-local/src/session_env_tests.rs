//! The per-session env overlay of the local commands (specs/fork-rust-official-auth-plugins.md, E1). Fake tokens only.
//! Needs `/bin/bash`; skipped on Windows, where the Bash tool needs Git Bash.
#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "the test makes a workspace directory and reads back a file a command wrote"
)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use rust_cli_kernel_api::env::{CommandKind, EnvPath, Origin};
use rust_cli_kernel_api::env_shell::{BackgroundCommand, HookIo};
use rust_cli_kernel_api::ids::{EnvironmentId, Generation, RunId, ShellTaskId};

use super::*;
use crate::ShellConfig;

const TOKEN: &str = "FAKE-ENDPOINT-TOKEN-0001";

/// Gives `s1` an overlay, and records the sessions asked about and released.
#[derive(Default)]
struct Source {
    asked: Mutex<Vec<String>>,
    released: Mutex<Vec<String>>,
}

#[async_trait]
impl SessionCommandEnv for Source {
    async fn env_for(&self, session: &SessionId) -> Option<BTreeMap<String, String>> {
        self.asked.lock().unwrap().push(session.as_str().to_owned());
        (session.as_str() == "s1").then(|| {
            [
                (
                    "ZCODE_OFFICIAL_ENDPOINT".to_owned(),
                    "/tmp/fake.sock".to_owned(),
                ),
                ("ZCODE_OFFICIAL_ENDPOINT_TOKEN".to_owned(), TOKEN.to_owned()),
            ]
            .into()
        })
    }

    async fn release(&self, session: &SessionId) {
        self.released
            .lock()
            .unwrap()
            .push(session.as_str().to_owned());
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    root: PathBuf,
    commands: SessionEnvCommands,
    source: Arc<Source>,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let root = base.join("work");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(base.join("home")).unwrap();
    let shell = ShellConfig {
        scratch: base.join("scratch"),
        ledger: base.join("ledger"),
        bash: Some(PathBuf::from("/bin/bash")),
        bwrap: None,
        env: vec![
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            (
                "HOME".to_owned(),
                base.join("home").to_string_lossy().into_owned(),
            ),
        ]
        .into(),
        embedded: None,
    };
    let env = Arc::new(LocalEnvironment::new(Some(base.join("home"))).with_shell(shell));
    let source = Arc::new(Source::default());
    Harness {
        _dir: dir,
        root,
        commands: SessionEnvCommands::new(env, source.clone()),
        source,
    }
}

fn context(operation: &str, origin: Origin) -> OperationContext {
    OperationContext::new(
        EnvironmentId::new("local"),
        Generation::new("g"),
        OperationId::new(operation),
        origin,
    )
}

fn agent(session: &str) -> Origin {
    Origin::Agent {
        session: SessionId::new(session),
        run: RunId::new("r1"),
    }
}

async fn output_of(
    harness: &Harness,
    operation: &str,
    origin: Origin,
    kind: CommandKind,
) -> String {
    let workspace = WorkspaceRef {
        environment: EnvironmentId::new("local"),
        root: EnvPath::new(harness.root.to_string_lossy()),
    };
    let request = StartCommand {
        timeout_ms: Some(10_000),
        kind,
        ..StartCommand::new(
            "printf '%s|%s' \"${ZCODE_OFFICIAL_ENDPOINT:-none}\" \"${ZCODE_OFFICIAL_ENDPOINT_TOKEN:-none}\"",
            EnvPath::new(harness.root.to_string_lossy()),
            ShellTaskId::new(format!("t-{operation}")),
        )
    };
    let mut events = harness
        .commands
        .start_command(&workspace, context(operation, origin), request)
        .await
        .unwrap();
    let mut output = Vec::new();
    while let Some(event) = events.next().await {
        match event.unwrap() {
            CommandEvent::Output { data, .. } => output.extend(data),
            CommandEvent::Finished { .. } => break,
            _ => {}
        }
    }
    String::from_utf8(output).unwrap()
}

#[tokio::test]
async fn a_foreground_command_of_a_session_gets_its_endpoint_env() {
    let h = harness();
    let out = output_of(&h, "op1", agent("s1"), CommandKind::default()).await;
    assert_eq!(out, format!("/tmp/fake.sock|{TOKEN}"));
}

#[tokio::test]
async fn a_user_command_with_a_session_gets_it_too() {
    let h = harness();
    let origin = Origin::User {
        session: Some(SessionId::new("s1")),
    };
    assert_eq!(
        output_of(&h, "op1", origin, CommandKind::default()).await,
        format!("/tmp/fake.sock|{TOKEN}")
    );
}

#[tokio::test]
async fn a_background_command_gets_it_as_well() {
    let h = harness();
    let kind = CommandKind::Background {
        background: BackgroundCommand {
            description: "print".to_owned(),
            tool_use: None,
            kind: Default::default(),
        },
    };
    let workspace = WorkspaceRef {
        environment: EnvironmentId::new("local"),
        root: EnvPath::new(h.root.to_string_lossy()),
    };
    // A background command's stream is not its output: it writes the pair to a file in the workspace instead.
    let request = StartCommand {
        timeout_ms: None,
        kind,
        ..StartCommand::new(
            "printf '%s' \"${ZCODE_OFFICIAL_ENDPOINT_TOKEN:-none}\" > seen.txt",
            EnvPath::new(h.root.to_string_lossy()),
            ShellTaskId::new("t-bg"),
        )
    };
    let mut events = h
        .commands
        .start_command(&workspace, context("bg", agent("s1")), request)
        .await
        .unwrap();
    while let Some(event) = events.next().await {
        if matches!(event.unwrap(), CommandEvent::Finished { .. }) {
            break;
        }
    }
    let seen = h.root.join("seen.txt");
    for _ in 0..100 {
        if seen.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), TOKEN);
    assert_eq!(h.source.asked.lock().unwrap().as_slice(), ["s1"]);
}

#[tokio::test]
async fn another_session_a_hook_and_a_command_without_a_session_get_nothing() {
    let h = harness();
    assert_eq!(
        output_of(&h, "op1", agent("s2"), CommandKind::default()).await,
        "none|none"
    );
    assert_eq!(
        output_of(
            &h,
            "op2",
            Origin::User { session: None },
            CommandKind::default()
        )
        .await,
        "none|none"
    );
    // A hook command is not asked about at all.
    h.source.asked.lock().unwrap().clear();
    let hook = CommandKind::Hook {
        hook: HookIo::default(),
    };
    let _ = output_of(&h, "op3", agent("s1"), hook).await;
    assert!(h.source.asked.lock().unwrap().is_empty());
}

/// `/clear` and `/resume` close the session with `forget = false` so its background commands keep running; the
/// endpoint token of a command started before must keep working, so nothing is released then.
#[tokio::test]
async fn a_close_that_keeps_background_commands_keeps_the_token() {
    let h = harness();
    h.commands
        .close_session(&SessionId::new("s1"), false)
        .await
        .unwrap();
    assert!(h.source.released.lock().unwrap().is_empty());
    // The same session still asks for the same pair afterwards.
    let again = output_of(&h, "op9", agent("s1"), CommandKind::default()).await;
    assert_eq!(again, format!("/tmp/fake.sock|{TOKEN}"));
}

#[tokio::test]
async fn closing_a_session_for_good_releases_what_was_issued_for_it() {
    let h = harness();
    h.commands
        .close_session(&SessionId::new("s1"), true)
        .await
        .unwrap();
    assert_eq!(h.source.released.lock().unwrap().as_slice(), ["s1"]);
}
