//! The rows of the shared index a dream's filter reads: every live session of any task type, with the stored incognito profile.

use rust_cli_kernel_api::incognito::IncognitoProfile;
use rust_cli_kernel_api::store::{SessionStore, StoreQueries};

use crate::tests::{TestStore, meta};

#[tokio::test]
async fn every_live_session_is_a_source_with_its_workspace_and_profile() {
    let t = TestStore::new();
    t.store.create(meta("sess_a", "/w", "")).await.unwrap();
    t.store.create(meta("sess_b", "/other", "")).await.unwrap();
    t.connection()
        .execute_batch(
            "alter table session add column fork_incognito text;
             update session set task_type = 'fork' where id = 'sess_b';
             update session set fork_incognito = '{\"projectInstructions\":false,\"skills\":false,\"hooks\":false,\"plugins\":false,\"mcp\":false,\"customAgents\":false,\"memory\":true,\"outputStyle\":false,\"systemPromptOverrides\":false,\"identity\":false,\"harness\":false,\"environment\":false,\"automationTools\":false}' where id = 'sess_b';",
        )
        .unwrap();
    let mut sources = t.store.dream_sources().await.unwrap();
    sources.sort_by(|left, right| left.id.as_str().cmp(right.id.as_str()));
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].directory, "/w");
    assert_eq!(sources[0].incognito, None);
    assert_eq!(sources[0].task_type.as_deref(), Some("interactive"));
    assert_eq!(sources[1].directory, "/other");
    assert_eq!(sources[1].task_type.as_deref(), Some("fork"));
    let kept = sources[1].incognito.expect("a stored profile");
    assert!(kept.memory);
    assert_eq!(
        kept,
        IncognitoProfile {
            memory: true,
            ..IncognitoProfile::LOCKDOWN
        }
    );
}

#[tokio::test]
async fn a_deleted_session_is_not_a_source() {
    let t = TestStore::new();
    t.store.create(meta("sess_a", "/w", "")).await.unwrap();
    t.store.create(meta("sess_b", "/w", "")).await.unwrap();
    t.connection()
        .execute_batch("update session set time_deleted = 1 where id = 'sess_b';")
        .unwrap();
    let sources = t.store.dream_sources().await.unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].id.as_str(), "sess_a");
}

#[tokio::test]
async fn an_unknown_task_type_reads_as_interactive() {
    let t = TestStore::new();
    t.store.create(meta("sess_a", "/w", "")).await.unwrap();
    t.connection()
        .execute_batch("update session set task_type = 'future_kind' where id = 'sess_a';")
        .unwrap();
    let sources = t.store.dream_sources().await.unwrap();
    assert_eq!(sources[0].task_type.as_deref(), Some("interactive"));
}
