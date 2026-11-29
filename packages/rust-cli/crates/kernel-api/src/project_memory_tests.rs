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
    gates.ensure(&id("root")).await.unwrap();
    assert!(gates.host(&id("child")).enabled);
    assert!(gates.ensure(&id("child")).await.unwrap().enabled);
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_fork_copies_the_frozen_value_of_its_parent() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.ensure(&id("parent")).await.unwrap();
    gates.inherit(&id("parent"), &id("fork"));
    assert!(gates.host(&id("fork")).enabled);
    gates.ensure(&id("fork")).await.unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_fork_of_a_parent_without_a_value_asks_like_a_new_session() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.inherit(&id("parent"), &id("fork"));
    assert_eq!(gates.known(&id("fork")), None);
    gates.ensure(&id("fork")).await.unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_closed_session_forgets_and_asks_again() {
    let source = Fixed::new(true);
    let gates = ProjectMemoryGates::new(source.clone());
    gates.ensure(&id("s1")).await.unwrap();
    gates.forget(&id("s1"));
    assert_eq!(gates.known(&id("s1")), None);
    gates.ensure(&id("s1")).await.unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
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
