//! Node `prepareOffPeakTurn` (`ownsTurn`): a notification turn the run's background work causes after the run's own turn is
//! the run's turn.
use rust_cli_kernel_api::agents::OffPeakAgentWork;
use rust_cli_kernel_api::session_api::TurnOutcome;
use serde_json::Value;

use crate::off_peak_control::{OffPeakRuns, PendingRun};

fn pending(selection: Option<rust_cli_kernel_api::model::ModelSelection>) -> PendingRun {
    PendingRun {
        session: "sess_1".to_owned(),
        execution_id: "exe_1".to_owned(),
        off_peak_task_id: "oft_1".to_owned(),
        ticket_id: "tkt_1".to_owned(),
        provider_id: "prov".to_owned(),
        provider_error_code: "3105".to_owned(),
        selection,
        request_auth: None,
    }
}

fn open_run(runs: &OffPeakRuns, selection: Option<rust_cli_kernel_api::model::ModelSelection>) {
    runs.admit("sess_1", "cmd_1", pending(selection)).unwrap();
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
}

fn work(running: bool, notifying: bool) -> OffPeakAgentWork {
    OffPeakAgentWork { running, notifying }
}

fn kinds(notes: &[Value]) -> Vec<String> {
    notes
        .iter()
        .map(|note| match note["type"].as_str() {
            Some("state_changed") => {
                format!("state:{}", note["state"].as_str().unwrap_or_default())
            }
            other => other.unwrap_or_default().to_owned(),
        })
        .collect()
}

/// The bound turn gets the run's model, holds a round (so the run does not complete under it), and its end is the run's
/// main end with its own outcome.
#[test]
fn a_notification_turn_of_the_runs_work_becomes_the_runs_turn() {
    let runs = OffPeakRuns::default();
    let run_model = rust_cli_kernel_api::testing::selection();
    open_run(&runs, Some(run_model.clone()));
    let _ = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    let _ = runs.apply_work("sess_1", "exe_1", work(false, true), false);
    // The agent's notice starts a turn: it is bound before its `TurnStarted`.
    assert_eq!(
        runs.bind_notice_turn("sess_1", "turn_2", "exe_1"),
        Some(Some(run_model))
    );
    // The notice is committed and the turn runs: no work is left, yet the run stays open while it runs.
    let notes = runs.apply_work("sess_1", "exe_1", work(false, false), false);
    assert!(
        !kinds(&notes).contains(&"completed".to_owned()),
        "the bound turn holds the run open: {notes:?}"
    );
    let notes = runs.turn_finished(
        "sess_1",
        "turn_2",
        &TurnOutcome::Failed {
            message: "boom".to_owned(),
            code: None,
            provider: None,
        },
    );
    assert!(notes.is_empty());
    let notes = runs.apply_work("sess_1", "exe_1", work(false, false), false);
    assert_eq!(
        kinds(&notes),
        ["state:completed", "ticket_released", "completed"]
    );
    assert_eq!(
        notes[2]["outcome"], "failed",
        "the last owning turn's outcome"
    );
}

/// The actor binds the next turn right after it appends the previous turn's end, so the bind can come before the pump
/// handles that end. Both turns are then the run's, and each end releases its own round.
#[test]
fn a_turn_bound_before_the_previous_turns_end_is_handled_leaves_the_run_consistent() {
    let runs = OffPeakRuns::default();
    open_run(&runs, None);
    assert!(runs.bind_notice_turn("sess_1", "turn_2", "exe_1").is_some());
    let _ = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    let notes = runs.apply_work("sess_1", "exe_1", work(false, false), false);
    assert!(
        !kinds(&notes).contains(&"completed".to_owned()),
        "turn_2 still runs: {notes:?}"
    );
    let _ = runs.turn_finished(
        "sess_1",
        "turn_2",
        &TurnOutcome::Failed {
            message: "boom".to_owned(),
            code: None,
            provider: None,
        },
    );
    let notes = runs.apply_work("sess_1", "exe_1", work(false, false), false);
    assert_eq!(
        kinds(&notes),
        ["state:completed", "ticket_released", "completed"]
    );
    assert_eq!(notes[2]["outcome"], "failed");
}

#[test]
fn a_notification_turn_is_not_bound_to_a_run_that_cannot_own_it() {
    let runs = OffPeakRuns::default();
    open_run(&runs, None);
    let _ = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    // Another execution, another session.
    assert!(runs.bind_notice_turn("sess_1", "turn_2", "exe_9").is_none());
    assert!(runs.bind_notice_turn("sess_2", "turn_2", "exe_1").is_none());
    // The user's run.
    let _ = runs.take_over("sess_1", rust_cli_kernel_api::testing::selection());
    assert!(runs.bind_notice_turn("sess_1", "turn_2", "exe_1").is_none());
    // An ended run.
    let ended = OffPeakRuns::default();
    open_run(&ended, None);
    let _ = ended.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    let _ = ended.apply_work("sess_1", "exe_1", work(false, false), false);
    assert!(!ended.has_open_run("sess_1"));
    assert!(
        ended
            .bind_notice_turn("sess_1", "turn_2", "exe_1")
            .is_none()
    );
}
