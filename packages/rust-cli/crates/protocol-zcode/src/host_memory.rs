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

/// The switch of `session`, asking the Host when this is the first use. None without the table (a Host-less run), for a
/// session that is not open in this process (it has no workspace to ask with) and when the Host cannot answer; the
/// caller then omits the field (facts) or keeps `false` (ACK).
async fn switch_of(context: &Context, session: &str) -> Option<bool> {
    let gates = context.project_memory()?;
    context.workspace_of(session)?;
    let id = SessionId::new(session);
    match gates.ensure(&id).await {
        Ok(host) => Some(host.enabled),
        Err(error) => {
            tracing::warn!(
                event = "protocol.memory_switch.unavailable",
                session,
                error = %error,
                "the Host's memory switch could not be read"
            );
            None
        }
    }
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
        ack.memory_enabled = switch_of(context, &session).await.unwrap_or(false);
    }
    ack
}

/// Node `factBase`: `memoryEnabled` rides on every fact of a session whose value is known.
pub(crate) async fn stamp_facts(context: &Context, session: &str, facts: &mut [Value]) {
    if facts.is_empty() {
        return;
    }
    let Some(enabled) = switch_of(context, session).await else {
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
