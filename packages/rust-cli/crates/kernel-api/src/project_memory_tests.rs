use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

struct Fixed {
    host: HostMemory,
    reads: AtomicUsize,
    fail: bool,
}

impl Fixed {
    fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            host: HostMemory {
                enabled,
                index_as_context: false,
            },
            reads: AtomicUsize::new(0),
            fail: false,
        })
    }
}

#[async_trait]
impl ProjectMemorySource for Fixed {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err("the host is gone".to_owned())
        } else {
            Ok(self.host)
        }
    }
}

fn id(text: &str) -> SessionId {
    SessionId::new(text)
}

fn with_child_of_root(gates: &ProjectMemoryGates) {
    gates.set_roots(Arc::new(|session: &SessionId| {
        if session.as_str() == "child" {
            SessionId::new("root")
        } else {
            session.clone()
        }
    }));
}

#[tokio::test]
async fn a_session_is_off_until_the_host_answered() {
    let gates = ProjectMemoryGates::new(Fixed::new(true));
    assert!(!gates.host(&id("s1")).enabled);
    gates.open(&id("s1"));
    assert_eq!(gates.known(&id("s1")), None);
    let read = gates.ensure(&id("s1")).await.unwrap();
    assert!(read.enabled);
    assert!(gates.host(&id("s1")).enabled);
    assert_eq!(gates.known(&id("s1")), Some(true));
}

#[tokio::test]
async fn the_host_is_asked_once_per_root_session() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.open(&id("s1"));
    for _ in 0..3 {
        gates.ensure(&id("s1")).await.unwrap();
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_read_is_not_remembered() {
    let source = Arc::new(Fixed {
        host: HostMemory::default(),
        reads: AtomicUsize::new(0),
        fail: true,
    });
    let gates = ProjectMemoryGates::new(source.clone());
    gates.open(&id("s1"));
    assert!(gates.ensure(&id("s1")).await.is_err());
    assert!(gates.ensure(&id("s1")).await.is_err());
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    assert_eq!(gates.known(&id("s1")), None);
}

#[tokio::test]
async fn a_child_reads_its_roots_value_and_never_asks() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    with_child_of_root(&gates);
    gates.open(&id("root"));
    gates.ensure(&id("root")).await.unwrap();
    assert!(gates.host(&id("child")).enabled);
    assert!(gates.ensure(&id("child")).await.unwrap().enabled);
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_fork_copies_the_frozen_value_of_its_parent() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.open(&id("parent"));
    gates.ensure(&id("parent")).await.unwrap();
    gates.inherit(&id("parent"), &id("fork"));
    assert!(gates.host(&id("fork")).enabled);
    gates.ensure(&id("fork")).await.unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

/// Node copies the parent's values (`source.kind === "inherit"`): a fork never reads the Host on its own. When the
/// parent has no value yet, the fork shares the parent's pending read, so both see one answer.
#[tokio::test]
async fn a_fork_of_a_parent_without_a_value_shares_the_parents_read() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.open(&id("parent"));
    gates.inherit(&id("parent"), &id("fork"));
    assert_eq!(gates.known(&id("fork")), None);
    let (fork_id, parent_id) = (id("fork"), id("parent"));
    let (fork, parent) = tokio::join!(gates.ensure(&fork_id), gates.ensure(&parent_id));
    assert_eq!(fork, parent);
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    assert_eq!(gates.known(&id("parent")), Some(true));
}

/// A source whose reads wait for the test and then answer with the value the test chose for that read.
struct Gated {
    reads: AtomicUsize,
    waiting: Mutex<Vec<tokio::sync::oneshot::Receiver<bool>>>,
}

#[async_trait]
impl ProjectMemorySource for Gated {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let answer = { self.waiting.lock().unwrap().remove(0) };
        let enabled = answer.await.map_err(|error| error.to_string())?;
        Ok(HostMemory {
            enabled,
            index_as_context: false,
        })
    }
}

/// Node takes a fresh snapshot per cold materialization: a read that is still pending when the session closes must not
/// write into the reopened session, whose own read wins.
#[tokio::test]
async fn a_read_pending_at_close_does_not_overwrite_the_reopened_session() {
    let (first_tx, first_rx) = tokio::sync::oneshot::channel();
    let (second_tx, second_rx) = tokio::sync::oneshot::channel();
    let source = Arc::new(Gated {
        reads: AtomicUsize::new(0),
        waiting: Mutex::new(vec![first_rx, second_rx]),
    });
    let gates = Arc::new(ProjectMemoryGates::new(source.clone()));
    gates.open(&id("s1"));
    let old = tokio::spawn({
        let gates = gates.clone();
        async move { gates.ensure(&id("s1")).await }
    });
    while source.reads.load(Ordering::SeqCst) < 1 {
        tokio::task::yield_now().await;
    }
    gates.forget(&id("s1"));
    gates.open(&id("s1"));
    let reopened = tokio::spawn({
        let gates = gates.clone();
        async move { gates.ensure(&id("s1")).await }
    });
    while source.reads.load(Ordering::SeqCst) < 2 {
        tokio::task::yield_now().await;
    }
    // The old read answers first, with the old value; the reopened session's own read answers after it.
    first_tx.send(true).unwrap();
    let _ = old.await.unwrap();
    second_tx.send(false).unwrap();
    assert!(!reopened.await.unwrap().unwrap().enabled);
    assert_eq!(
        gates.known(&id("s1")),
        Some(false),
        "the reopened value wins"
    );
}

#[tokio::test]
async fn a_closed_session_forgets_and_asks_again() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.open(&id("s1"));
    gates.ensure(&id("s1")).await.unwrap();
    gates.forget(&id("s1"));
    assert_eq!(gates.known(&id("s1")), None);
    gates.open(&id("s1"));
    gates.ensure(&id("s1")).await.unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
}

/// A close that lands between the open and the read must not leave a generation behind: `ensure` only fills a registered
/// session, so a closed one reads nothing, and the reopen asks again.
#[tokio::test]
async fn a_close_before_the_read_leaves_no_generation_behind() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.open(&id("s1"));
    gates.forget(&id("s1"));
    assert!(gates.ensure(&id("s1")).await.is_err(), "closed");
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
    assert_eq!(gates.known(&id("s1")), None);
    gates.open(&id("s1"));
    assert!(gates.ensure(&id("s1")).await.unwrap().enabled);
    assert_eq!(source.reads.load(Ordering::SeqCst), 1, "the reopen asked");
}

/// A fork of a parent that is no longer open copies nothing and creates nothing for the parent.
#[tokio::test]
async fn a_fork_of_a_closed_parent_gets_no_generation() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.inherit(&id("parent"), &id("fork"));
    assert!(gates.ensure(&id("fork")).await.is_err());
    gates.open(&id("parent"));
    assert_eq!(
        gates.known(&id("parent")),
        None,
        "no cell was made for the closed parent"
    );
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
}

fn open_gate() -> MemoryGate {
    MemoryGate {
        host: true,
        feature: true,
        use_memory: true,
        incognito_keeps_memory: true,
        main_equivalent: true,
        has_storage_root: true,
        local_primary: true,
    }
}

/// Node `resolveEnabledProjectMemoryRoot` (enabled, use not false, a storage root, a main task type) with `enabled`
/// the product of the Host switch, `features.memory` and the incognito key; plus the decision that a remote primary
/// environment has no project memory.
#[test]
fn the_gate_opens_only_when_every_input_allows() {
    assert!(open_gate().is_open());
    type Close = fn(&mut MemoryGate);
    let closed: [(&str, Close); 7] = [
        ("host", |gate| gate.host = false),
        ("feature", |gate| gate.feature = false),
        ("use", |gate| gate.use_memory = false),
        ("incognito", |gate| gate.incognito_keeps_memory = false),
        ("task type", |gate| gate.main_equivalent = false),
        ("storage root", |gate| gate.has_storage_root = false),
        ("remote", |gate| gate.local_primary = false),
    ];
    for (name, close) in closed {
        let mut gate = open_gate();
        close(&mut gate);
        assert!(!gate.is_open(), "{name}");
    }
}

/// Node `runtime-config.ts`: the Host switch writes `memory.enabled` only when off, so an on switch leaves
/// `features.memory` in charge. The effective `enabled` is the product, never an override of a disabled feature.
#[test]
fn the_host_switch_never_turns_a_disabled_feature_on() {
    let mut gate = open_gate();
    gate.feature = false;
    assert!(!gate.is_open());
    assert!(!gate.enabled());
    let mut gate = open_gate();
    gate.host = false;
    assert!(!gate.enabled());
    assert!(open_gate().enabled());
}

#[test]
fn a_session_is_registered_from_its_open_to_its_close() {
    let gates = ProjectMemoryGates::new(Fixed::new(true));
    assert!(!gates.registered(&id("s1")));
    gates.open(&id("s1"));
    assert!(gates.registered(&id("s1")));
    gates.forget(&id("s1"));
    assert!(!gates.registered(&id("s1")));
}

#[test]
fn a_fork_is_registered_through_its_parent_and_a_child_through_its_root() {
    let gates = ProjectMemoryGates::new(Fixed::new(true));
    with_child_of_root(&gates);
    gates.open(&id("root"));
    gates.inherit(&id("root"), &id("fork"));
    assert!(gates.registered(&id("fork")));
    assert!(gates.registered(&id("child")));
    assert!(!gates.registered(&id("stranger")));
}

#[test]
fn only_a_root_session_is_main_equivalent() {
    let gates = ProjectMemoryGates::new(Fixed::new(true));
    assert!(gates.is_root(&id("s1")));
    with_child_of_root(&gates);
    assert!(gates.is_root(&id("root")));
    assert!(gates.is_root(&id("fork")));
    assert!(!gates.is_root(&id("child")));
}
