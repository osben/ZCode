//! The Host's project memory switch in the main loop (specs/fork-rust-project-memory.md, slices 1 and 2): a session whose open
//! read failed asks again before its first request, and a session that never registered a generation is left alone.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::project_memory::{HostMemory, ProjectMemoryGates, ProjectMemorySource};
use rust_cli_kernel_api::testing::{ScriptedModel, text_response};

use super::tests::{parts, request, scope};

/// Fails the first reads, then answers.
struct Flaky {
    reads: AtomicUsize,
    failures: usize,
}

#[async_trait]
impl ProjectMemorySource for Flaky {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        let attempt = self.reads.fetch_add(1, Ordering::SeqCst);
        if attempt < self.failures {
            Err("the host is gone".to_owned())
        } else {
            Ok(HostMemory {
                enabled: true,
                index_as_context: false,
            })
        }
    }
}

async fn run_with(gates: Arc<ProjectMemoryGates>) -> usize {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let request = request("hi");
    let mut parts = parts(model.clone(), Vec::new());
    parts.project_memory = Some(gates);
    let (scope, _sink) = scope(parts, &request, Abort::new());
    super::run(scope, request).await.unwrap();
    model.requests().len()
}

#[tokio::test]
async fn a_registered_session_whose_open_read_failed_asks_again_before_its_first_request() {
    let source = Arc::new(Flaky {
        reads: AtomicUsize::new(0),
        failures: 1,
    });
    let gates = Arc::new(ProjectMemoryGates::new(source.clone()));
    let session = SessionId::new("sess_1");
    gates.open(&session);
    // The open's own read failed and was logged: the value is unknown.
    assert!(gates.ensure(&session).await.is_err());
    assert_eq!(gates.known(&session), None);
    assert_eq!(run_with(gates.clone()).await, 1);
    assert_eq!(gates.known(&session), Some(true));
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
}

/// A run whose read still fails is not failed here: the memory stays off for it and the next run asks again.
#[tokio::test]
async fn a_read_that_keeps_failing_does_not_fail_the_run() {
    let source = Arc::new(Flaky {
        reads: AtomicUsize::new(0),
        failures: usize::MAX,
    });
    let gates = Arc::new(ProjectMemoryGates::new(source));
    gates.open(&SessionId::new("sess_1"));
    assert_eq!(run_with(gates.clone()).await, 1);
    assert_eq!(gates.known(&SessionId::new("sess_1")), None);
}

/// A session that did not come through the open that registers a generation (an internal helper session) is not read for.
#[tokio::test]
async fn an_unregistered_session_makes_no_read() {
    let source = Arc::new(Flaky {
        reads: AtomicUsize::new(0),
        failures: 0,
    });
    let gates = Arc::new(ProjectMemoryGates::new(source.clone()));
    assert_eq!(run_with(gates).await, 1);
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
}
