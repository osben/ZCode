use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

struct Fixed {
    mode: HostToolSearchMode,
    reads: AtomicUsize,
    fail: bool,
}

impl Fixed {
    fn new(mode: HostToolSearchMode) -> Arc<Self> {
        Arc::new(Self {
            mode,
            reads: AtomicUsize::new(0),
            fail: false,
        })
    }
}

#[async_trait]
impl ToolSearchModeSource for Fixed {
    async fn read(&self, _session: &SessionId) -> Result<HostToolSearchMode, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err("the host is gone".to_owned())
        } else {
            Ok(self.mode)
        }
    }
}

fn id(text: &str) -> SessionId {
    SessionId::new(text)
}

#[tokio::test]
async fn a_session_is_off_until_the_host_answered() {
    let modes = ToolSearchModes::new(Fixed::new(HostToolSearchMode::Local));
    assert_eq!(modes.mode(&id("s1")), HostToolSearchMode::Off);
    assert_eq!(modes.ensure(&id("s1")).await, Ok(HostToolSearchMode::Local));
    assert_eq!(modes.mode(&id("s1")), HostToolSearchMode::Local);
}

#[tokio::test]
async fn the_host_is_asked_once_per_root_session() {
    let source = Fixed::new(HostToolSearchMode::Auto);
    let modes = ToolSearchModes::new(source.clone());
    for _ in 0..3 {
        modes.ensure(&id("s1")).await.unwrap();
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_read_is_not_remembered() {
    let source = Arc::new(Fixed {
        mode: HostToolSearchMode::Local,
        reads: AtomicUsize::new(0),
        fail: true,
    });
    let modes = ToolSearchModes::new(source.clone());
    assert!(modes.ensure(&id("s1")).await.is_err());
    assert!(modes.ensure(&id("s1")).await.is_err());
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    assert_eq!(modes.mode(&id("s1")), HostToolSearchMode::Off);
}

#[tokio::test]
async fn a_child_reads_its_roots_mode_and_never_asks() {
    let source = Fixed::new(HostToolSearchMode::Local);
    let modes = ToolSearchModes::new(source.clone());
    modes.set_roots(Arc::new(|session: &SessionId| {
        if session.as_str() == "child" {
            SessionId::new("root")
        } else {
            session.clone()
        }
    }));
    modes.ensure(&id("root")).await.unwrap();
    assert_eq!(modes.mode(&id("child")), HostToolSearchMode::Local);
    modes.ensure(&id("child")).await.unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_fork_keeps_its_parents_mode_when_the_setting_changed() {
    let modes = ToolSearchModes::new(Fixed::new(HostToolSearchMode::Off));
    modes.record(&id("parent"), HostToolSearchMode::Local);
    modes.inherit(&id("parent"), &id("fork"));
    // The Host now says off, but the fork already has its parent's value and never asks.
    assert_eq!(
        modes.ensure(&id("fork")).await,
        Ok(HostToolSearchMode::Local)
    );
}

#[tokio::test]
async fn two_sessions_with_different_modes_do_not_affect_each_other() {
    let modes = ToolSearchModes::new(Fixed::new(HostToolSearchMode::Off));
    modes.record(&id("a"), HostToolSearchMode::Local);
    modes.record(&id("b"), HostToolSearchMode::Off);
    assert_eq!(modes.mode(&id("a")), HostToolSearchMode::Local);
    assert_eq!(modes.mode(&id("b")), HostToolSearchMode::Off);
}

#[tokio::test]
async fn forgetting_a_session_asks_again_on_the_next_open() {
    let source = Fixed::new(HostToolSearchMode::Local);
    let modes = ToolSearchModes::new(source.clone());
    modes.ensure(&id("s1")).await.unwrap();
    modes.forget(&id("s1"));
    assert_eq!(modes.mode(&id("s1")), HostToolSearchMode::Off);
    modes.ensure(&id("s1")).await.unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
}
