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

/// A port whose run was taken over by the user: it still names the run's ticket, but also the user's model.
struct TakenOver {
    user: ModelSelection,
    taken: bool,
    run: Option<ModelSelection>,
}

#[async_trait]
impl rust_cli_kernel_api::off_peak::OffPeakPort for TakenOver {
    fn ticket(
        &self,
        _session: &rust_cli_kernel_api::ids::SessionId,
        _execution: &str,
    ) -> Option<TicketSource> {
        Some(TicketSource(Arc::new(Takeover {
            polls: AtomicUsize::new(0),
            user: self.user.clone(),
        })))
    }

    fn user_selection(&self, execution: &str) -> Option<ModelSelection> {
        (self.taken && execution == "exe_1").then(|| self.user.clone())
    }

    fn run_selection(&self, execution: &str) -> Option<ModelSelection> {
        (!self.taken && execution == "exe_1")
            .then(|| self.run.clone())
            .flatten()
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

/// Node `subagentModelOverride` is cleared at the takeover: a subagent that starts (or resumes) after it runs on the
/// user's model and on no ticket, never on the run's model without one (that would bill the plan quota).
#[tokio::test]
async fn a_subagent_started_after_a_takeover_uses_the_users_model_and_no_ticket() {
    use rust_cli_kernel_api::model::QuerySource;
    use rust_cli_kernel_api::orchestration::QueryRunner;
    for taken in [true, false] {
        let model = Arc::new(ScriptedModel::new(vec![text_response(&["done"])]));
        let mut child = request("go");
        child.source = QuerySource::Subagent("general-purpose".to_owned());
        child.off_peak_execution = Some("exe_1".to_owned());
        let run_model = child.selection.clone();
        let user = user_model();
        let port = Arc::new(TakenOver {
            user: user.clone(),
            taken,
            run: None,
        });
        let runner =
            crate::QueryLoop::new(parts(model.clone(), Vec::new())).with_off_peak(Some(port));
        let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
        runner.run(child, sink, Abort::new()).await.unwrap();
        let seen = model.requests();
        assert_eq!(seen.len(), 1);
        if taken {
            assert_eq!(seen[0].selection, user);
            assert!(seen[0].options.off_peak_ticket.is_none());
        } else {
            assert_eq!(seen[0].selection, run_model);
            assert!(seen[0].options.off_peak_ticket.is_some());
        }
    }
}

/// Node `runExploreAgent`: while the run is open and not the user's, every child is forced onto the run's model, over a
/// model its definition pins, so a child never runs on a model the run's ticket was not issued for. It keeps the ticket.
#[tokio::test]
async fn a_subagent_of_an_open_run_is_forced_onto_the_run_s_model_over_a_pinned_one() {
    use rust_cli_kernel_api::model::QuerySource;
    use rust_cli_kernel_api::orchestration::QueryRunner;
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["done"])]));
    let mut child = request("go");
    child.source = QuerySource::Subagent("general-purpose".to_owned());
    child.off_peak_execution = Some("exe_1".to_owned());
    let mut pinned = rust_cli_kernel_api::testing::selection();
    pinned.model = "pinned-model".to_owned();
    child.selection = pinned.clone();
    let mut run_model = rust_cli_kernel_api::testing::selection();
    run_model.model = "run-model".to_owned();
    let port = Arc::new(TakenOver {
        user: user_model(),
        taken: false,
        run: Some(run_model.clone()),
    });
    let runner = crate::QueryLoop::new(parts(model.clone(), Vec::new())).with_off_peak(Some(port));
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    runner.run(child, sink, Abort::new()).await.unwrap();
    let seen = model.requests();
    assert_eq!(seen[0].selection, run_model);
    assert!(seen[0].options.off_peak_ticket.is_some());
}
