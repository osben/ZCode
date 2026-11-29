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

/// Node fails the run when the Host's startup preferences cannot be read: the memory branch propagates like tool search.
#[tokio::test]
async fn a_read_that_keeps_failing_fails_the_run_before_any_request() {
    let source = Arc::new(Flaky {
        reads: AtomicUsize::new(0),
        failures: usize::MAX,
    });
    let gates = Arc::new(ProjectMemoryGates::new(source));
    gates.open(&SessionId::new("sess_1"));
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let request = request("hi");
    let mut parts = parts(model.clone(), Vec::new());
    parts.project_memory = Some(gates.clone());
    let (scope, _sink) = scope(parts, &request, Abort::new());
    let error = super::run(scope, request).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("memory switch could not be read"),
        "{error}"
    );
    assert!(model.requests().is_empty());
    assert_eq!(gates.known(&SessionId::new("sess_1")), None);
}

/// Both reads wired to one source object; the tool-search read answers and the memory read fails, so the run fails in the
/// memory branch.
#[derive(Default)]
struct Shared {
    fail: bool,
    reads: AtomicUsize,
}

#[async_trait]
impl ProjectMemorySource for Shared {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err("the host is gone".to_owned())
        } else {
            Ok(HostMemory::default())
        }
    }
}

#[async_trait]
impl rust_cli_kernel_api::tool_search_mode::ToolSearchModeSource for Shared {
    async fn read(
        &self,
        _session: &SessionId,
    ) -> Result<rust_cli_prompts::models::HostToolSearchMode, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        // The tool-search read always answers, so a failure can only come from the memory branch.
        Ok(rust_cli_prompts::models::HostToolSearchMode::Off)
    }
}

async fn run_shared(fail: bool) -> (Result<(), String>, usize) {
    let shared = Arc::new(Shared {
        fail,
        reads: AtomicUsize::new(0),
    });
    let gates = Arc::new(ProjectMemoryGates::new(shared.clone()));
    gates.open(&SessionId::new("sess_1"));
    let modes = Arc::new(rust_cli_kernel_api::tool_search_mode::ToolSearchModes::new(
        shared,
    ));
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let request = request("hi");
    let mut parts = parts(model.clone(), Vec::new());
    parts.project_memory = Some(gates);
    parts.tool_search_modes = Some(modes);
    let (scope, _sink) = scope(parts, &request, Abort::new());
    let outcome = super::run(scope, request)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string());
    (outcome, model.requests().len())
}

#[tokio::test]
async fn a_failed_shared_preferences_read_fails_the_run_and_a_good_one_passes() {
    let (outcome, requests) = run_shared(true).await;
    assert!(
        outcome
            .unwrap_err()
            .contains("memory switch could not be read"),
        "the memory branch must be the one that fails"
    );
    assert_eq!(requests, 0);
    let (outcome, requests) = run_shared(false).await;
    assert!(outcome.is_ok());
    assert_eq!(requests, 1);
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
