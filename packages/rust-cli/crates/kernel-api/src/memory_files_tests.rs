use std::path::PathBuf;

use super::*;

#[tokio::test]
async fn a_session_has_the_root_it_registered_until_it_forgets_it() {
    let table = MemoryFileRootTable::new();
    let main = SessionId::new("sess_main");
    let child = SessionId::new("sess_subagent_agent_1");
    assert_eq!(table.root(&main).await, None);

    table.set(&main, PathBuf::from("/storage/memories/projects/p/memory"));
    assert_eq!(
        table.root(&main).await.as_deref(),
        Some("/storage/memories/projects/p/memory")
    );
    // A child never reads its parent's root.
    assert_eq!(table.root(&child).await, None);

    table.forget(&main);
    assert_eq!(table.root(&main).await, None);
}

#[tokio::test]
async fn a_second_registration_replaces_the_first() {
    let table = MemoryFileRootTable::new();
    let session = SessionId::new("sess_main");
    table.set(&session, PathBuf::from("/a"));
    table.set(&session, PathBuf::from("/b"));
    assert_eq!(table.root(&session).await.as_deref(), Some("/b"));
}

/// An incognito session without `memory` has no root, whatever the table or the fallback holds for it.
#[tokio::test]
async fn an_excluded_session_has_no_root() {
    let table = MemoryFileRootTable::new();
    let session = SessionId::new("sess_main");
    table.set(&session, PathBuf::from("/own"));
    table.set_excluded(std::sync::Arc::new(|session: &SessionId| {
        session.as_str() == "sess_main"
    }));
    assert_eq!(table.root(&session).await, None);
    let other = SessionId::new("sess_other");
    table.set(&other, PathBuf::from("/other"));
    assert_eq!(table.root(&other).await.as_deref(), Some("/other"));
}

/// A table with a fallback: a session's own entry wins, anything else asks the fallback (the project root the gate resolves).
#[tokio::test]
async fn an_entry_wins_over_the_fallback_and_a_forgotten_entry_falls_back() {
    struct Project;
    #[async_trait::async_trait]
    impl MemoryFileRoots for Project {
        async fn root(&self, session: &SessionId) -> Option<String> {
            (session.as_str() == "sess_main").then(|| "/project".to_owned())
        }
    }
    let table = MemoryFileRootTable::new().with_fallback(std::sync::Arc::new(Project));
    let main = SessionId::new("sess_main");
    let child = SessionId::new("sess_subagent_agent_1");
    assert_eq!(table.root(&main).await.as_deref(), Some("/project"));
    assert_eq!(table.root(&child).await, None);
    table.set(&child, PathBuf::from("/own"));
    assert_eq!(table.root(&child).await.as_deref(), Some("/own"));
    table.set(&main, PathBuf::from("/override"));
    assert_eq!(table.root(&main).await.as_deref(), Some("/override"));
    table.forget(&main);
    assert_eq!(table.root(&main).await.as_deref(), Some("/project"));
}
