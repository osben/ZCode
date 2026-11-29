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
