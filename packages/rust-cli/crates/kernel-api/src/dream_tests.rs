use super::*;

fn update(summary: &str) -> MemoryUpdate {
    MemoryUpdate {
        paths: vec!["/m/a.md".to_owned()],
        in_context_paths: Vec::new(),
        summary: summary.to_owned(),
    }
}

#[test]
fn an_update_is_taken_once() {
    let table = MemoryUpdates::default();
    let session = SessionId::new("s");
    table.set(&session, update("first"));
    assert_eq!(table.take(&session), Some(update("first")));
    assert_eq!(table.take(&session), None);
}

#[test]
fn a_newer_update_replaces_an_untaken_one() {
    let table = MemoryUpdates::default();
    let session = SessionId::new("s");
    table.set(&session, update("old"));
    table.set(&session, update("new"));
    assert_eq!(table.take(&session), Some(update("new")));
}

#[test]
fn a_restore_keeps_a_newer_update() {
    let table = MemoryUpdates::default();
    let session = SessionId::new("s");
    table.restore(&session, update("put back"));
    assert_eq!(table.take(&session), Some(update("put back")));
    table.set(&session, update("newer"));
    table.restore(&session, update("put back"));
    assert_eq!(table.take(&session), Some(update("newer")));
}

#[test]
fn sessions_do_not_share_updates_and_forget_drops_them() {
    let table = MemoryUpdates::default();
    let (a, b) = (SessionId::new("a"), SessionId::new("b"));
    table.set(&a, update("for a"));
    assert_eq!(table.take(&b), None);
    table.forget(&a);
    assert_eq!(table.take(&a), None);
}
