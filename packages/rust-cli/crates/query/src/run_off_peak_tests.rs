//! The off-peak run's own turn after the user took the run over (Node `refreshOffPeakTurnAfterTakeover`): from the next
//! request on it uses the user's model and no ticket.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::model::{ModelError, ModelSelection};
use rust_cli_kernel_api::off_peak_ticket::{OffPeakTicketSource, Ticket, TicketSource};
use rust_cli_kernel_api::orchestration::QueryStop;
use rust_cli_kernel_api::testing::{ScriptedModel, text_response, tool_use_response};
use serde_json::json;

use crate::RunScope;
use crate::run::tests::{parts, request};

/// A source whose run is the user's from its second poll on.
struct Takeover {
    polls: AtomicUsize,
    user: ModelSelection,
}

#[async_trait]
impl OffPeakTicketSource for Takeover {
    async fn acquire(&self) -> Result<Ticket, ModelError> {
        Ok(Ticket {
            id: "tkt_1".to_owned(),
            auth: None,
        })
    }

    fn refused_as_expired(&self, _provider: &str, _error: &ModelError) -> bool {
        false
    }

    async fn expired(&self, _ticket_id: &str) -> Result<(), ModelError> {
        Ok(())
    }

    fn user_selection(&self) -> Option<ModelSelection> {
        (self.polls.fetch_add(1, Ordering::SeqCst) > 0).then(|| self.user.clone())
    }
}

fn user_model() -> ModelSelection {
    let mut user = rust_cli_kernel_api::testing::selection();
    user.model = "user-model".to_owned();
    user
}

#[tokio::test]
async fn a_taken_over_run_s_next_request_uses_the_users_model_and_no_ticket() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("toolu_1", "Read", &json!({"file_path": "a"})),
        text_response(&["done"]),
        text_response(&["unused"]),
    ]));
    let request = request("go");
    let off_peak_model = request.selection.clone();
    let user = user_model();
    assert_ne!(off_peak_model, user);
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    let mut scope = RunScope::new(
        &request,
        sink,
        parts(model.clone(), Vec::new()),
        Abort::new(),
    );
    scope.off_peak_ticket = Some(TicketSource(Arc::new(Takeover {
        polls: AtomicUsize::new(0),
        user: user.clone(),
    })));
    let stop = crate::run::run(Arc::new(scope), request).await.unwrap();
    assert_eq!(stop, QueryStop::Completed);
    let seen = model.requests();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].selection, off_peak_model);
    assert!(
        seen[0].options.off_peak_ticket.is_some(),
        "before the takeover the request is on the ticket"
    );
    assert_eq!(seen[1].selection, user);
    assert!(
        seen[1].options.off_peak_ticket.is_none(),
        "after it the request is an ordinary one"
    );
}

/// A source with no takeover leaves every request on the run's model and ticket.
#[tokio::test]
async fn a_run_nobody_took_over_keeps_its_model_and_ticket() {
    struct Never;
    #[async_trait]
    impl OffPeakTicketSource for Never {
        async fn acquire(&self) -> Result<Ticket, ModelError> {
            Ok(Ticket {
                id: "tkt_1".to_owned(),
                auth: None,
            })
        }
        fn refused_as_expired(&self, _provider: &str, _error: &ModelError) -> bool {
            false
        }
        async fn expired(&self, _ticket_id: &str) -> Result<(), ModelError> {
            Ok(())
        }
    }
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("toolu_1", "Read", &json!({"file_path": "a"})),
        text_response(&["done"]),
    ]));
    let request = request("go");
    let off_peak_model = request.selection.clone();
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    let mut scope = RunScope::new(
        &request,
        sink,
        parts(model.clone(), Vec::new()),
        Abort::new(),
    );
    scope.off_peak_ticket = Some(TicketSource(Arc::new(Never)));
    crate::run::run(Arc::new(scope), request).await.unwrap();
    let seen = model.requests();
    assert_eq!(seen.len(), 2);
    for request in &seen {
        assert_eq!(request.selection, off_peak_model);
        assert!(request.options.off_peak_ticket.is_some());
    }
}

/// A port that answers every child binding with one fixed snapshot (the choice of model and ticket are one answer).
struct Binds(Option<rust_cli_kernel_api::off_peak::ChildBinding>);

#[async_trait]
impl rust_cli_kernel_api::off_peak::OffPeakPort for Binds {
    fn child_binding(
        &self,
        execution: &str,
    ) -> Option<rust_cli_kernel_api::off_peak::ChildBinding> {
        assert_eq!(execution, "exe_1");
        self.0.clone()
    }

    async fn request(
        &self,
        _session: &rust_cli_kernel_api::ids::SessionId,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, rust_cli_kernel_api::off_peak::OffPeakError> {
        unreachable!("no host request in this test")
    }
}

/// Runs a subagent request of execution `exe_1`, whose definition pins `pinned`, against a port that answers `binding`.
async fn child_requests(
    binding: Option<rust_cli_kernel_api::off_peak::ChildBinding>,
    pinned: ModelSelection,
) -> Vec<rust_cli_kernel_api::model::ModelRequest> {
    use rust_cli_kernel_api::model::QuerySource;
    use rust_cli_kernel_api::orchestration::QueryRunner;
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["done"])]));
    let mut child = request("go");
    child.source = QuerySource::Subagent("general-purpose".to_owned());
    child.off_peak_execution = Some("exe_1".to_owned());
    child.selection = pinned;
    let runner = crate::QueryLoop::new(parts(model.clone(), Vec::new()))
        .with_off_peak(Some(Arc::new(Binds(binding))));
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    runner.run(child, sink, Abort::new()).await.unwrap();
    model.requests()
}

fn pinned_model() -> ModelSelection {
    let mut pinned = rust_cli_kernel_api::testing::selection();
    pinned.model = "pinned-model".to_owned();
    pinned
}

fn a_ticket() -> TicketSource {
    TicketSource(Arc::new(Takeover {
        polls: AtomicUsize::new(0),
        user: user_model(),
    }))
}

/// Node `runExploreAgent`: while the run is open, a child is forced onto the model and the ticket of one binding, over a
/// model its definition pins. The model and the ticket come from one answer, so a child never sends the run's model
/// without the ticket that goes with it.
#[tokio::test]
async fn a_subagent_of_an_open_run_gets_the_models_and_ticket_of_one_binding() {
    let mut run_model = rust_cli_kernel_api::testing::selection();
    run_model.model = "run-model".to_owned();
    let seen = child_requests(
        Some(rust_cli_kernel_api::off_peak::ChildBinding {
            selection: Some(run_model.clone()),
            ticket: Some(a_ticket()),
        }),
        pinned_model(),
    )
    .await;
    assert_eq!(seen[0].selection, run_model);
    assert!(seen[0].options.off_peak_ticket.is_some());
}

/// After a takeover the binding is the user's model and no ticket.
#[tokio::test]
async fn a_subagent_bound_after_a_takeover_uses_the_users_model_and_no_ticket() {
    let user = user_model();
    let seen = child_requests(
        Some(rust_cli_kernel_api::off_peak::ChildBinding {
            selection: Some(user.clone()),
            ticket: None,
        }),
        pinned_model(),
    )
    .await;
    assert_eq!(seen[0].selection, user);
    assert!(seen[0].options.off_peak_ticket.is_none());
}

/// A run that ended (no binding) leaves the child on its definition's model and on no ticket.
#[tokio::test]
async fn a_subagent_of_an_ended_run_keeps_its_own_model_and_no_ticket() {
    let seen = child_requests(None, pinned_model()).await;
    assert_eq!(seen[0].selection, pinned_model());
    assert!(seen[0].options.off_peak_ticket.is_none());
}

/// Node `refreshOffPeakTurnAfterTakeover` is called by the main turn only; a child keeps the binding it started with.
#[tokio::test]
async fn a_running_subagent_keeps_its_model_and_ticket_through_a_takeover() {
    use rust_cli_kernel_api::model::QuerySource;
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("toolu_1", "Read", &json!({"file_path": "a"})),
        text_response(&["done"]),
    ]));
    let mut child = request("go");
    child.source = QuerySource::Subagent("general-purpose".to_owned());
    let run_model = child.selection.clone();
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    let mut scope = RunScope::new(&child, sink, parts(model.clone(), Vec::new()), Abort::new());
    scope.off_peak_ticket = Some(TicketSource(Arc::new(Takeover {
        polls: AtomicUsize::new(0),
        user: user_model(),
    })));
    crate::run::run(Arc::new(scope), child).await.unwrap();
    let seen = model.requests();
    assert_eq!(seen.len(), 2);
    for request in &seen {
        assert_eq!(request.selection, run_model);
        assert!(request.options.off_peak_ticket.is_some());
    }
}
