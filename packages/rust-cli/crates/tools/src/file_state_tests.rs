use super::*;
use rust_cli_kernel_api::ids::MachineName;

fn state(content: &str, version: &str) -> FileState {
    FileState {
        content: content.to_owned(),
        baseline: Baseline::Version(FileVersion::new(version)),
        offset: Some(1),
        limit: None,
        partial: false,
        not_in_context: false,
    }
}

#[test]
fn sessions_are_isolated_and_forgotten_on_close() {
    let store = ReadFileState::default();
    let (a, b) = (SessionId::new("a"), SessionId::new("b"));
    store.set_at(&a, &MachineName::primary(), "/w/x", state("x", "v1"));
    assert!(store.get_at(&b, &MachineName::primary(), "/w/x").is_none());
    store.fork(&a, &b);
    assert_eq!(
        store
            .get_at(&b, &MachineName::primary(), "/w/x")
            .unwrap()
            .content,
        "x"
    );
    store.forget(&a);
    assert!(store.get_at(&a, &MachineName::primary(), "/w/x").is_none());
    assert!(store.get_at(&b, &MachineName::primary(), "/w/x").is_some());
}

#[test]
fn least_recently_used_entries_and_sessions_are_evicted() {
    let store = ReadFileState::default();
    let session = SessionId::new("s");
    for index in 0..=MAX_ENTRIES {
        store.set_at(
            &session,
            &MachineName::primary(),
            &format!("/w/{index}"),
            state("x", "v"),
        );
    }
    assert!(
        store
            .get_at(&session, &MachineName::primary(), "/w/0")
            .is_none()
    );
    assert!(
        store
            .get_at(
                &session,
                &MachineName::primary(),
                &format!("/w/{MAX_ENTRIES}")
            )
            .is_some()
    );
    for index in 0..MAX_SESSIONS {
        store.set_at(
            &SessionId::new(format!("other{index}")),
            &MachineName::primary(),
            "/w/x",
            state("x", "v"),
        );
    }
    assert!(
        store
            .get_at(&session, &MachineName::primary(), "/w/1")
            .is_none()
    );
}

#[test]
fn changes_are_judged_by_version_then_by_content_for_full_views() {
    let full = state("same", "v1");
    assert!(!full.changed(&FileVersion::new("v1"), || None));
    assert!(!full.changed(&FileVersion::new("v2"), || Some("same".to_owned())));
    assert!(full.changed(&FileVersion::new("v2"), || Some("other".to_owned())));
    let ranged = FileState {
        offset: Some(5),
        ..state("same", "v1")
    };
    assert!(ranged.changed(&FileVersion::new("v2"), || Some("same".to_owned())));
    let restored = FileState {
        baseline: Baseline::Content,
        ..state("same", "v1")
    };
    assert!(!restored.changed(&FileVersion::new("any"), || Some("same".to_owned())));
    assert!(restored.changed(&FileVersion::new("any"), || Some("new".to_owned())));
}

#[test]
fn limited_reads_count_as_full_only_when_the_file_ended_early() {
    let short = FileState {
        limit: Some(10),
        ..state("a\nb", "v")
    };
    assert!(short.is_full_view());
    let cut = FileState {
        limit: Some(2),
        ..state("a\nb", "v")
    };
    assert!(!cut.is_full_view());
    let hidden = FileState {
        not_in_context: true,
        offset: None,
        ..state("a", "v")
    };
    assert!(hidden.is_full_view() && !hidden.is_in_context());
}

/// 压缩时的清空（compact.md §3.4，先取出再清空）：返回清空前的路径，最近用过的在前；别的会话不动。
#[test]
fn clearing_for_compaction_returns_the_paths_most_recent_first() {
    use rust_cli_kernel_api::tool::ReadFileStates;
    let store = ReadFileState::default();
    let (a, b) = (SessionId::new("a"), SessionId::new("b"));
    store.set_at(&a, &MachineName::primary(), "/w/old", state("o", "v"));
    store.set_at(&a, &MachineName::primary(), "/w/new", state("n", "v"));
    store.set_at(&b, &MachineName::primary(), "/w/other", state("x", "v"));
    // 读一次也算用过（LRU）。
    assert!(
        store
            .get_at(&a, &MachineName::primary(), "/w/old")
            .is_some()
    );
    assert_eq!(ReadFileStates::clear(&store, &a), ["/w/old", "/w/new"]);
    assert!(
        store
            .get_at(&a, &MachineName::primary(), "/w/old")
            .is_none()
    );
    assert!(
        store
            .get_at(&a, &MachineName::primary(), "/w/new")
            .is_none()
    );
    assert!(
        store
            .get_at(&b, &MachineName::primary(), "/w/other")
            .is_some()
    );
    assert!(ReadFileStates::clear(&store, &SessionId::new("none")).is_empty());
}

#[test]
fn a_pinned_copy_survives_other_sessions_and_does_not_count_toward_their_eviction() {
    let store = ReadFileState::default();
    let machine = MachineName::primary();
    let main = SessionId::new("main");
    store.set_at(&main, &machine, "/w/x", state("x", "v1"));
    let copy = SessionId::new("main/memory-agent-0");
    store.fork_pinned(&main, &copy);
    // The copy waits while other sessions are touched, one fewer than the limit besides Main.
    for n in 0..(MAX_SESSIONS - 1) {
        store.set_at(
            &SessionId::new(format!("other-{n}")),
            &machine,
            "/w/y",
            state("y", "v1"),
        );
    }
    assert!(
        store.get_at(&main, &machine, "/w/x").is_some(),
        "the copy took a slot of Main's"
    );
    // Many more sessions evict the oldest ordinary ones, never the copy.
    for n in 0..(MAX_SESSIONS * 2) {
        store.set_at(
            &SessionId::new(format!("later-{n}")),
            &machine,
            "/w/y",
            state("y", "v1"),
        );
    }
    let kept = store.get_at(&copy, &machine, "/w/x").unwrap();
    assert_eq!(kept.content, "x");
    assert_eq!(kept.baseline, Baseline::Version(FileVersion::new("v1")));
    // Forgetting the copy frees it.
    store.forget(&copy);
    assert!(store.get_at(&copy, &machine, "/w/x").is_none());
}
