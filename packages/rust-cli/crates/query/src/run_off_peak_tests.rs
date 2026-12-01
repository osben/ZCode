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
    // The loop reports the model it moved to, which the session extracts memory with after the turn.
    let report = rust_cli_kernel_api::orchestration::TakenOverModel::default();
    scope.taken_over_model = Some(report.clone());
    assert_eq!(report.get(), None);
    let stop = crate::run::run(Arc::new(scope), request).await.unwrap();
    assert_eq!(stop, QueryStop::Completed);
    assert_eq!(report.get(), Some(user.clone()));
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

/// A port that must not be asked for a ticket: a subagent's model and ticket were chosen together at its start.
struct NoLookup;

#[async_trait]
impl rust_cli_kernel_api::off_peak::OffPeakPort for NoLookup {
    fn ticket(
        &self,
        _session: &rust_cli_kernel_api::ids::SessionId,
        _execution: &str,
    ) -> Option<TicketSource> {
        panic!("a subagent's ticket is never looked up by its execution")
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

async fn requests_of(
    source: rust_cli_kernel_api::model::QuerySource,
    ticket: Option<TicketSource>,
) -> Vec<rust_cli_kernel_api::model::ModelRequest> {
    use rust_cli_kernel_api::orchestration::QueryRunner;
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["done"])]));
    let mut bound = request("go");
    bound.source = source;
    bound.off_peak_execution = Some("exe_1".to_owned());
    bound.off_peak_ticket = ticket;
    let runner = crate::QueryLoop::new(parts(model.clone(), Vec::new()))
        .with_off_peak(Some(Arc::new(NoLookup)));
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    runner.run(bound, sink, Abort::new()).await.unwrap();
    model.requests()
}

/// A subagent or a compaction request that its owner bound carries its ticket and uses no other.
#[tokio::test]
async fn a_request_bound_by_its_owner_is_sent_on_its_ticket() {
    use rust_cli_kernel_api::model::QuerySource;
    for source in [
        QuerySource::Subagent("general-purpose".to_owned()),
        QuerySource::Compact,
    ] {
        let ticket = a_ticket();
        let seen = requests_of(source, Some(ticket.clone())).await;
        assert_eq!(seen[0].options.off_peak_ticket, Some(ticket));
    }
}

/// An execution alone puts a subagent or a compaction request on no ticket (and asks the port for none): a child
/// bound to the user's run, or to no run, carries none.
#[tokio::test]
async fn a_subagent_without_a_bound_ticket_is_sent_on_none() {
    use rust_cli_kernel_api::model::QuerySource;
    for source in [
        QuerySource::Subagent("general-purpose".to_owned()),
        QuerySource::Compact,
    ] {
        let seen = requests_of(source, None).await;
        assert!(seen[0].options.off_peak_ticket.is_none());
    }
}

fn a_ticket() -> TicketSource {
    TicketSource(Arc::new(Takeover {
        polls: AtomicUsize::new(0),
        user: user_model(),
    }))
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
    let ticket = TicketSource(Arc::new(Takeover {
        polls: AtomicUsize::new(0),
        user: user_model(),
    }));
    scope.off_peak_ticket = Some(ticket.clone());
    crate::run::run(Arc::new(scope), child).await.unwrap();
    let seen = model.requests();
    assert_eq!(seen.len(), 2);
    for request in &seen {
        assert_eq!(request.selection, run_model);
        assert_eq!(request.options.off_peak_ticket.as_ref(), Some(&ticket));
    }
}
