//! Fork: where a failed model request failed, for the compact summary's non-streaming replay (Node
//! `classifyStreamFailurePhase` in `adapters/src/model/runner-stream.ts`, read by `isCompactSummarySetupFailure`).
//! A request may carry a probe ([`FailureProbe`] on [`crate::model::RequestOptions`]); the transport writes it and the
//! caller reads it after the stream failed. `None` is an ordinary request and changes nothing.

use std::sync::{Arc, Mutex};

/// How far the last attempt got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FailurePhase {
    /// Nothing is known: a failure before any response (network, local setup).
    #[default]
    Unknown,
    /// The attempt failed before its request was sent: an endpoint refresh, a ticket or admission wait, a local error
    /// (Node `streamIteratorCreated === false`, `request_setup` with no HTTP status).
    SetupNoStatus,
    /// The endpoint answered with a non-2xx status and no body was read as a stream (Node `request_setup`).
    Setup { status: u16 },
    /// A 2xx response was opened (Node `response_body`).
    Body,
}

/// A shared cell the transport writes. Equality is identity, like a ticket source.
#[derive(Debug, Clone, Default)]
pub struct FailureProbe(Arc<Mutex<FailurePhase>>);

impl FailureProbe {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, phase: FailurePhase) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = phase;
    }

    pub fn phase(&self) -> FailurePhase {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl PartialEq for FailureProbe {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
