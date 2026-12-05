//! The system prompt override port of the desktop app-server (specs/fork-rust-communication-prompt.md C5,
//! specs/fork-rust-system-prompt-keys.md K3): read from the home's `system-prompt` directory, frozen per session, dropped when
//! the session closes.

#![allow(
    clippy::disallowed_methods,
    reason = "test: prepares a temporary home with the standard library"
)]

use std::path::Path;

use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::prompt_overrides::PromptOverrides;

use super::OverrideFiles;

fn write_key(home: &Path, key: &str, text: &str) {
    let directory = home.join(".zcode").join("system-prompt");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join(format!("{key}.md")), text).unwrap();
}

fn write(home: &Path, text: &str) {
    write_key(home, "communication", text);
}

async fn communication(files: &OverrideFiles, session: &SessionId) -> Option<String> {
    files.overrides(session).await.communication
}

#[tokio::test]
async fn a_session_reads_the_file_once_and_keeps_it() {
    let home = tempfile::tempdir().unwrap();
    write(home.path(), " first ");
    let files = OverrideFiles::new(Some(home.path().to_path_buf()));
    let session = SessionId::new("s");
    assert_eq!(
        communication(&files, &session).await.as_deref(),
        Some("first")
    );
    // Node freezes the overrides when the runtime is created: a changed file does not reach this session.
    write(home.path(), "second");
    assert_eq!(
        communication(&files, &session).await.as_deref(),
        Some("first")
    );
    // A new session reads the file again.
    assert_eq!(
        communication(&files, &SessionId::new("t")).await.as_deref(),
        Some("second")
    );
}

#[tokio::test]
async fn a_closed_session_reads_the_file_again() {
    let home = tempfile::tempdir().unwrap();
    write(home.path(), "first");
    let files = OverrideFiles::new(Some(home.path().to_path_buf()));
    let session = SessionId::new("s");
    assert_eq!(
        communication(&files, &session).await.as_deref(),
        Some("first")
    );
    write(home.path(), "second");
    files.forget(&session);
    assert_eq!(
        communication(&files, &session).await.as_deref(),
        Some("second")
    );
}

#[tokio::test]
async fn no_home_and_no_file_mean_no_override() {
    let files = OverrideFiles::new(None);
    assert_eq!(communication(&files, &SessionId::new("s")).await, None);
    let home = tempfile::tempdir().unwrap();
    let files = OverrideFiles::new(Some(home.path().to_path_buf()));
    assert_eq!(communication(&files, &SessionId::new("s")).await, None);
}

/// All five keys come from the one read of the session and stay with it.
#[tokio::test]
async fn all_keys_are_read_together_and_frozen_together() {
    let home = tempfile::tempdir().unwrap();
    write_key(home.path(), "cli-prefix", " prefix ");
    write_key(home.path(), "identity-intro", "intro");
    write_key(home.path(), "harness", "# Harness\n- one");
    write_key(home.path(), "context-management", "context");
    write(home.path(), "talk");
    let files = OverrideFiles::new(Some(home.path().to_path_buf()));
    let session = SessionId::new("s");
    let first = files.overrides(&session).await;
    assert_eq!(first.cli_prefix.as_deref(), Some("prefix"));
    assert_eq!(first.identity_intro.as_deref(), Some("intro"));
    assert_eq!(first.harness.as_deref(), Some("# Harness\n- one"));
    assert_eq!(first.context_management.as_deref(), Some("context"));
    assert_eq!(first.communication.as_deref(), Some("talk"));
    write_key(home.path(), "harness", "changed");
    write_key(home.path(), "cli-prefix", "changed");
    assert_eq!(files.overrides(&session).await, first);
    // A closed session reads all of them again.
    files.forget(&session);
    let again = files.overrides(&session).await;
    assert_eq!(again.harness.as_deref(), Some("changed"));
    assert_eq!(again.cli_prefix.as_deref(), Some("changed"));
}
