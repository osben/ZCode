//! Fork (specs/fork-rust-project-memory.md section 1.8): the session's frozen Host memory switch on the wire. Node's V4
//! gateway reads it from the session record (`getSessionMemoryEnabled`) for two things: the ACK of an accepted command
//! and every live telemetry fact. Here the value comes from [`ProjectMemoryGates`], which asks the Host on first use, so
//! the value is in before the first fact or acknowledgement that needs it, not only at the first model request.
//!
//! [`ProjectMemoryGates`]: rust_cli_kernel_api::project_memory::ProjectMemoryGates

use rust_cli_kernel_api::ids::SessionId;
use serde_json::{Value, json};

use crate::context::Context;
use crate::inbox::{Ack, Envelope, Status};

/// The switch of `session` when it is known. The ACK path (`prime`) also starts the read of an unknown one in a detached
/// task: the ACK never waits for the Host (a Host that is slow or does not answer must not hold commands back), and the
/// value is in the table by the next ACK or fact. None without the table (a Host-less run), for a session that is not
/// open in this process (it has no workspace to ask with) and when the value is not known yet; the caller then omits
/// the field (facts) or keeps `false` (ACK).
fn switch_of(context: &Context, session: &str, prime: bool) -> Option<bool> {
    let gates = context.project_memory()?;
    context.workspace_of(session)?;
    let id = SessionId::new(session);
    if let Some(known) = gates.known(&id) {
        return Some(known);
    }
    if prime && let Some(primed) = context.mark_memory_primed(session) {
        let gates = gates.clone();
        let session = session.to_owned();
        drop(tokio::spawn(async move {
            if let Err(error) = gates.ensure(&id).await {
                rust_cli_base::sync::LockUnpoisoned::lock_unpoisoned(&*primed).remove(&session);
                tracing::warn!(
                    event = "protocol.memory_switch.unavailable",
                    session,
                    error = %error,
                    "the Host's memory switch could not be read"
                );
            }
        }));
    }
    None
}

/// Node `v4-gateway.ts`: only an accepted command carries the value. A create names the new session in its result;
/// every other command names the envelope's session.
pub(crate) async fn stamp_ack(context: &Context, envelope: &Envelope, mut ack: Ack) -> Ack {
    if ack.status != Status::Accepted {
        return ack;
    }
    let result = ack.result.as_ref();
    let session = match result.and_then(|result| result["type"].as_str()) {
        Some("createSession" | "createSelectionSideSession") => result
            .and_then(|result| result["sessionId"].as_str())
            .map(str::to_owned),
        _ => envelope.session_id.clone(),
    };
    if let Some(session) = session {
        ack.memory_enabled = switch_of(context, &session, true).unwrap_or(false);
    }
    ack
}

/// Node `factBase`: `memoryEnabled` rides on every fact of a session whose value is known.
pub(crate) fn stamp_facts(context: &Context, session: &str, facts: &mut [Value]) {
    if facts.is_empty() {
        return;
    }
    let Some(enabled) = switch_of(context, session, false) else {
        return;
    };
    for fact in facts {
        if let Some(fact) = fact.as_object_mut() {
            fact.insert("memoryEnabled".to_owned(), json!(enabled));
        }
    }
}

#[cfg(test)]
#[path = "host_memory_tests.rs"]
mod tests;
