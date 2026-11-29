//! Fork (specs/fork-rust-project-memory.md section 1.8): the session's frozen Host memory switch on the wire. Node's V4
//! gateway reads it from the session record (`getSessionMemoryEnabled`) for two things: the ACK of an accepted command
//! and every live telemetry fact. Here the value comes from [`ProjectMemoryGates`], filled when the session opens, so the
//! value is in before the first acknowledgement or fact of the session.
//!
//! [`ProjectMemoryGates`]: rust_cli_kernel_api::project_memory::ProjectMemoryGates

use rust_cli_kernel_api::ids::SessionId;
use serde_json::{Value, json};

use crate::context::Context;
use crate::inbox::{Ack, Envelope, Status};

/// The switch of `session` when its snapshot is in. The snapshot is read and frozen when the session opens
/// (`Server::open_session`), before any ACK of the session is produced, as Node's materialization does. None without the
/// table (a Host-less run), for a session that is not open in this process and when the read failed; the caller then
/// omits the field (facts) or keeps `false` (ACK).
fn switch_of(context: &Context, session: &str) -> Option<bool> {
    let gates = context.project_memory()?;
    context.workspace_of(session)?;
    gates.known(&SessionId::new(session))
}

/// Node `v4-gateway.ts`: only an accepted command carries the value. A create names the new session in its result;
/// every other command names the envelope's session.
pub(crate) fn stamp_ack(context: &Context, envelope: &Envelope, mut ack: Ack) -> Ack {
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
        ack.memory_enabled = switch_of(context, &session).unwrap_or(false);
    }
    ack
}

/// Node `factBase`: `memoryEnabled` rides on every fact of a session whose value is known.
pub(crate) fn stamp_facts(context: &Context, session: &str, facts: &mut [Value]) {
    if facts.is_empty() {
        return;
    }
    let Some(enabled) = switch_of(context, session) else {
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
