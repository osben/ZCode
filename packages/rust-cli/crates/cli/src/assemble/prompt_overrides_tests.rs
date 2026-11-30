//! The `communication` override port of the desktop app-server (specs/fork-rust-communication-prompt.md, C5): read from the
//! home's `system-prompt` directory, frozen per session, dropped when the session closes.

#![allow(
    clippy::disallowed_methods,
    reason = "test: prepares a temporary home with the standard library"
)]

use std::path::Path;

use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::prompt_overrides::PromptOverrides;

use super::OverrideFiles;

fn write(home: &Path, text: &str) {
    let directory = home.join(".zcode").join("system-prompt");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("communication.md"), text).unwrap();
}

#[tokio::test]
async fn a_session_reads_the_file_once_and_keeps_it() {
    let home = tempfile::tempdir().unwrap();
    write(home.path(), " first ");
    let files = OverrideFiles::new(Some(home.path().to_path_buf()));
    let session = SessionId::new("s");
    assert_eq!(
        files.communication(&session).await.as_deref(),
        Some("first")
    );
    // Node freezes the overrides when the runtime is created: a changed file does not reach this session.
    write(home.path(), "second");
    assert_eq!(
        files.communication(&session).await.as_deref(),
        Some("first")
    );
    // A new session reads the file again.
    assert_eq!(
        files.communication(&SessionId::new("t")).await.as_deref(),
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
        files.communication(&session).await.as_deref(),
        Some("first")
    );
    write(home.path(), "second");
    files.forget(&session);
    assert_eq!(
        files.communication(&session).await.as_deref(),
        Some("second")
    );
}

#[tokio::test]
async fn no_home_and_no_file_mean_no_override() {
    let files = OverrideFiles::new(None);
    assert_eq!(files.communication(&SessionId::new("s")).await, None);
    let home = tempfile::tempdir().unwrap();
    let files = OverrideFiles::new(Some(home.path().to_path_buf()));
    assert_eq!(files.communication(&SessionId::new("s")).await, None);
}
