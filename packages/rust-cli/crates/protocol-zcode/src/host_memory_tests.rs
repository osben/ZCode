//! The Host's frozen memory switch on the wire (specs/fork-rust-project-memory.md section 1.8): the command ACK and the
//! live telemetry facts carry it, true as well as false.
use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::project_memory::{HostMemory, ProjectMemoryGates, ProjectMemorySource};
use serde_json::{Value, json};

use super::*;
use crate::inbox::{Ack, Envelope, Status};

struct Fixed(bool);

#[async_trait]
impl ProjectMemorySource for Fixed {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        Ok(HostMemory {
            enabled: self.0,
            index_as_context: false,
        })
    }
}

fn context() -> (rust_cli_base::TaskScope, Arc<Context>) {
    let scope = rust_cli_base::TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = rust_cli_protocol_core::connection::start(
        out,
        &scope.spawner(),
        rust_cli_protocol_core::connection::Options::default(),
    );
    let context = Arc::new(Context::new(
        peer,
        Arc::new(rust_cli_kernel_api::testing::FixedClock(5)),
    ));
    context.register("s1", "/w");
    context.register("new", "/w");
    (scope, context)
}

fn with_table(context: &Context, enabled: bool) {
    context.set_project_memory(Arc::new(ProjectMemoryGates::new(Arc::new(Fixed(enabled)))));
}

fn envelope(id: &str, kind: &str, session: Option<&str>) -> Envelope {
    serde_json::from_value(json!({
        "commandId": id, "clientId": "client", "sessionId": session, "type": kind, "payload": {},
    }))
    .unwrap()
}

/// Node `v4-gateway.ts` (`getSessionMemoryEnabled`): an accepted command's ACK carries the frozen Host switch of the
/// session it names. A create names the new session in its result; every other command names the envelope's session.
#[tokio::test]
async fn an_accepted_ack_carries_the_hosts_memory_switch() {
    for enabled in [true, false] {
        let (_scope, context) = context();
        with_table(&context, enabled);
        prime(&context, "s1").await;
        prime(&context, "new").await;
        let send = envelope("c1", "sendText", Some("s1"));
        let ack = stamp_ack(&context, &send, Ack::accepted("c1", 0, None)).await;
        assert_eq!(ack.memory_enabled, enabled, "an ordinary command");
        assert_eq!(ack.to_value()["memoryEnabled"], json!(enabled));
        let create = envelope("c2", "createSession", None);
        let created = Ack::accepted(
            "c2",
            0,
            Some(json!({"type": "createSession", "sessionId": "new"})),
        );
        assert_eq!(
            stamp_ack(&context, &create, created).await.memory_enabled,
            enabled,
            "the created session"
        );
    }
}

/// Only an accepted command with an open session carries the value; a refusal, a command without a session, an unopened
/// session and a process without the table keep `false`.
#[tokio::test]
async fn other_acks_keep_the_memory_switch_false() {
    let (_scope, context) = context();
    let send = envelope("c1", "sendText", Some("s1"));
    assert!(
        !stamp_ack(&context, &send, Ack::accepted("c1", 0, None))
            .await
            .memory_enabled,
        "no table"
    );
    with_table(&context, true);
    let refused = Ack::refused("c1", Status::Rejected, "proto.invalidPayload", "no", 0);
    assert!(!stamp_ack(&context, &send, refused).await.memory_enabled);
    let no_session = envelope("c3", "listThings", None);
    assert!(
        !stamp_ack(&context, &no_session, Ack::accepted("c3", 0, None))
            .await
            .memory_enabled
    );
    let unknown = envelope("c4", "sendText", Some("nobody"));
    assert!(
        !stamp_ack(&context, &unknown, Ack::accepted("c4", 0, None))
            .await
            .memory_enabled
    );
}

/// The value is read by the ACK path (or by a run) before facts carry it.
async fn prime(context: &Context, session: &str) {
    let gates = context.project_memory().unwrap();
    gates.ensure(&SessionId::new(session)).await.unwrap();
}

fn fact() -> Value {
    json!({"version": 1, "eventId": "e", "eventSeq": 1, "occurredAt": 2, "sessionId": "s1", "kind": "turn.started"})
}

/// Node `conversation-telemetry-facts.ts` `factBase`: the field is present when the session's value is known, true or
/// false, and absent when it is not.
#[tokio::test]
async fn facts_carry_the_value_when_it_is_known() {
    for enabled in [true, false] {
        let (_scope, context) = context();
        with_table(&context, enabled);
        let mut facts = vec![fact(), fact()];
        stamp_facts(&context, "s1", &mut facts);
        assert!(facts[0].get("memoryEnabled").is_none(), "not known yet");
        prime(&context, "s1").await;
        stamp_facts(&context, "s1", &mut facts);
        for fact in &facts {
            assert_eq!(fact["memoryEnabled"], json!(enabled));
        }
    }
    let (_scope, context) = context();
    let mut facts = vec![fact()];
    stamp_facts(&context, "s1", &mut facts);
    assert!(facts[0].get("memoryEnabled").is_none(), "no table");
    with_table(&context, true);
    prime(&context, "nobody").await;
    let mut facts = vec![fact()];
    stamp_facts(&context, "nobody", &mut facts);
    assert!(facts[0].get("memoryEnabled").is_none(), "unopened session");
}

/// A fork and a side chat keep the parent's value whatever the Host says now.
#[tokio::test]
async fn a_fork_keeps_the_frozen_value_of_its_parent() {
    let (_scope, context) = context();
    context.register("fork", "/w");
    let flips = Arc::new(Flips(std::sync::atomic::AtomicUsize::new(0)));
    context.set_project_memory(Arc::new(ProjectMemoryGates::new(flips)));
    prime(&context, "s1").await;
    let mut parent = vec![fact()];
    stamp_facts(&context, "s1", &mut parent);
    assert_eq!(parent[0]["memoryEnabled"], json!(true));
    context.inherit_host_preferences(&SessionId::new("s1"), &SessionId::new("fork"));
    let mut forked = vec![fact()];
    stamp_facts(&context, "fork", &mut forked);
    assert_eq!(forked[0]["memoryEnabled"], json!(true), "copied, not asked");
    // A session that is not a fork asks the Host, which now says off.
    prime(&context, "new").await;
    let mut other = vec![fact()];
    stamp_facts(&context, "new", &mut other);
    assert_eq!(other[0]["memoryEnabled"], json!(false));
}

/// A Host whose setting changes after the first answer: on, then off.
struct Flips(std::sync::atomic::AtomicUsize);

#[async_trait]
impl ProjectMemorySource for Flips {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        let before = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(HostMemory {
            enabled: before == 0,
            index_as_context: false,
        })
    }
}

/// The ACK never waits for the Host: the first ACK of a session says false and starts the read in a detached task; the
/// next ACK carries the answer. A Host that never answers is asked once and holds nothing back.
#[tokio::test]
async fn the_ack_primes_the_switch_without_waiting() {
    let (_scope, context) = context();
    with_table(&context, true);
    let send = envelope("c1", "sendText", Some("s1"));
    let first = stamp_ack(&context, &send, Ack::accepted("c1", 0, None)).await;
    assert!(!first.memory_enabled, "not known yet");
    let table = context.project_memory().unwrap().clone();
    for _ in 0..100 {
        if table.known(&SessionId::new("s1")).is_some() {
            break;
        }
        tokio::task::yield_now().await;
    }
    let second = stamp_ack(&context, &send, Ack::accepted("c1", 0, None)).await;
    assert!(second.memory_enabled);
}

#[tokio::test]
async fn an_unanswered_host_is_asked_once_per_session_and_holds_nothing_back() {
    struct Silent(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl ProjectMemorySource for Silent {
        async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::pending().await
        }
    }
    let (_scope, context) = context();
    let silent = Arc::new(Silent(Default::default()));
    context.set_project_memory(Arc::new(ProjectMemoryGates::new(silent.clone())));
    let send = envelope("c1", "sendText", Some("s1"));
    for _ in 0..3 {
        let ack = stamp_ack(&context, &send, Ack::accepted("c1", 0, None)).await;
        assert!(!ack.memory_enabled);
        tokio::task::yield_now().await;
    }
    assert_eq!(silent.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}
