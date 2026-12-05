//! Node `loadPersistedSystemPromptOverrides`, for the three memory keys and the five system prompt keys.

#![allow(
    clippy::disallowed_methods,
    reason = "test: prepares a temporary home with the standard library"
)]

use std::path::Path;

use rust_cli_kernel_api::prompt_overrides::SystemPromptOverrides;

use super::{MemoryOverrides, load_memory_overrides, load_system_prompt_overrides};

fn write(home: &Path, name: &str, text: &str) {
    let directory = home.join(".zcode").join("system-prompt");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join(name), text).unwrap();
}

#[tokio::test]
async fn a_home_without_the_directory_has_no_overrides() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        load_memory_overrides(home.path()).await,
        MemoryOverrides::default()
    );
}

#[tokio::test]
async fn each_key_reads_its_own_file_trimmed() {
    let home = tempfile::tempdir().unwrap();
    write(
        home.path(),
        "memory-guidance.md",
        "\n  guide {{memoryRoot}}\n\n",
    );
    write(home.path(), "memory-extraction.md", "extract");
    write(home.path(), "memory-dream.md", "\t dream \r\n");
    assert_eq!(
        load_memory_overrides(home.path()).await,
        MemoryOverrides {
            guidance: Some("guide {{memoryRoot}}".to_owned()),
            extraction: Some("extract".to_owned()),
            dream: Some("dream".to_owned()),
        }
    );
}

#[tokio::test]
async fn an_empty_or_blank_file_keeps_the_built_in_text() {
    let home = tempfile::tempdir().unwrap();
    write(home.path(), "memory-guidance.md", "");
    write(home.path(), "memory-extraction.md", " \n\t\n");
    write(home.path(), "memory-dream.md", "\u{FEFF}\n");
    assert_eq!(
        load_memory_overrides(home.path()).await,
        MemoryOverrides::default()
    );
}

/// `load_memory_overrides` reads its three keys only: a file for another key changes nothing there.
#[tokio::test]
async fn only_the_three_memory_keys_are_read() {
    let home = tempfile::tempdir().unwrap();
    for key in [
        "cli-prefix",
        "identity-intro",
        "harness",
        "communication",
        "context-management",
    ] {
        write(home.path(), &format!("{key}.md"), "other");
    }
    assert_eq!(
        load_memory_overrides(home.path()).await,
        MemoryOverrides::default()
    );
}

/// A read failure other than a missing file degrades to the built-in text (Node logs a warning).
#[tokio::test]
async fn an_unreadable_file_is_ignored() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join(".zcode").join("system-prompt");
    std::fs::create_dir_all(directory.join("memory-guidance.md")).unwrap();
    write(home.path(), "memory-dream.md", "dream");
    let loaded = load_memory_overrides(home.path()).await;
    assert_eq!(loaded.guidance, None);
    assert_eq!(loaded.dream.as_deref(), Some("dream"));
}

/// The five system prompt keys have their own reader, with the same trim and fallbacks as the memory keys.
#[tokio::test]
async fn the_system_prompt_overrides_are_read_trimmed() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        load_system_prompt_overrides(home.path()).await,
        SystemPromptOverrides::default()
    );
    write(
        home.path(),
        "communication.md",
        "\n\u{FEFF} Speak plainly. \n\n",
    );
    write(home.path(), "cli-prefix.md", " Prefix\r\n");
    write(home.path(), "identity-intro.md", "Intro");
    write(home.path(), "harness.md", "# Harness\n- One.\n");
    write(home.path(), "context-management.md", "\t# Context\n");
    assert_eq!(
        load_system_prompt_overrides(home.path()).await,
        SystemPromptOverrides {
            cli_prefix: Some("Prefix".to_owned()),
            identity_intro: Some("Intro".to_owned()),
            harness: Some("# Harness\n- One.".to_owned()),
            communication: Some("Speak plainly.".to_owned()),
            context_management: Some("# Context".to_owned()),
        }
    );
    write(home.path(), "communication.md", " \n\t ");
    write(home.path(), "harness.md", "");
    let loaded = load_system_prompt_overrides(home.path()).await;
    assert_eq!(loaded.communication, None);
    assert_eq!(loaded.harness, None);
}

/// The memory keys are not part of the system prompt read.
#[tokio::test]
async fn the_memory_keys_are_not_read_with_the_system_prompt_keys() {
    let home = tempfile::tempdir().unwrap();
    for key in ["memory-guidance", "memory-extraction", "memory-dream"] {
        write(home.path(), &format!("{key}.md"), "other");
    }
    assert_eq!(
        load_system_prompt_overrides(home.path()).await,
        SystemPromptOverrides::default()
    );
}

#[tokio::test]
async fn an_unreadable_system_prompt_file_keeps_the_default_of_that_key_only() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join(".zcode").join("system-prompt");
    std::fs::create_dir_all(directory.join("communication.md")).unwrap();
    write(home.path(), "harness.md", "kept");
    let loaded = load_system_prompt_overrides(home.path()).await;
    assert_eq!(loaded.communication, None);
    assert_eq!(loaded.harness.as_deref(), Some("kept"));
}
