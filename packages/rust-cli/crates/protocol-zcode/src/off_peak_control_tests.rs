//! The off-peak runs of a session and `v4/conversation/offPeakControl` (Node `off-peak/runtime.ts` `controlOffPeakRuntime`).
use serde_json::json;

use super::*;

fn runs_with_one() -> OffPeakRuns {
    let runs = OffPeakRuns::default();
    runs.start("sess_1", "exe_1", "oft_1", "tkt_1", "prov", "3105")
        .unwrap();
    runs
}

#[test]
fn a_session_holds_one_active_run_and_a_second_start_is_refused() {
    let runs = runs_with_one();
    assert_eq!(
        runs.start("sess_1", "exe_2", "oft_2", "tkt_2", "prov", "3105"),
        Err(StartError::AlreadyActive)
    );
    // Another session is independent.
    runs.start("sess_2", "exe_2", "oft_2", "tkt_2", "prov", "3105")
        .unwrap();
}

#[test]
fn control_matches_the_session_and_the_execution_or_answers_false() {
    let runs = runs_with_one();
    let cancel = json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"});
    assert!(!runs.control("sess_2", &cancel).accepted, "another session");
    let other = json!({"sessionId": "sess_1", "executionId": "exe_9", "action": "cancel"});
    assert!(
        !runs.control("sess_1", &other).accepted,
        "another execution"
    );
    assert!(runs.control("sess_1", &cancel).accepted);
}

#[test]
fn cancel_reports_the_state_the_ticket_and_the_completion_with_identity() {
    let runs = runs_with_one();
    let cancel = json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"});
    let control = runs.control("sess_1", &cancel);
    assert_eq!(
        control.notifications,
        vec![
            json!({"sessionId": "sess_1", "executionId": "exe_1", "offPeakTaskId": "oft_1",
                   "type": "state_changed", "state": "cancelled"}),
            json!({"sessionId": "sess_1", "executionId": "exe_1", "offPeakTaskId": "oft_1",
                   "type": "ticket_released", "ticketId": "tkt_1"}),
            json!({"sessionId": "sess_1", "executionId": "exe_1", "offPeakTaskId": "oft_1",
                   "type": "completed", "outcome": "stopped"}),
        ]
    );
    // A repeated cancel is accepted again with no new notifications.
    let again = runs.control("sess_1", &cancel);
    assert!(again.accepted);
    assert!(again.notifications.is_empty());
}

#[test]
fn replace_ticket_takes_the_renewal_the_run_asked_for_and_refuses_a_stale_one() {
    let runs = runs_with_one();
    // The run has not asked for a renewal yet: nothing to replace.
    let replace = json!({
        "sessionId": "sess_1", "executionId": "exe_1", "action": "replace_ticket",
        "renewalId": 1, "ticketId": "tkt_2", "requestAuth": {"apiKey": "k"},
    });
    assert!(!runs.control("sess_1", &replace).accepted);
    // The run's ticket expires: the lifecycle asks for renewal 1.
    let Expiry::Renewing(asked) = runs.expire_ticket("sess_1", "exe_1", "tkt_1") else {
        panic!("the current ticket asks for a renewal");
    };
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1]["type"], "ticket_needed");
    assert_eq!(asked[1]["renewalId"], 1);
    let control = runs.control("sess_1", &replace);
    assert!(control.accepted);
    assert_eq!(control.notifications[0]["type"], "ticket_released");
    assert!(
        !runs
            .control(
                "sess_1",
                &json!({
                    "sessionId": "sess_1", "executionId": "exe_1", "action": "replace_ticket",
                    "renewalId": 7, "ticketId": "tkt_3", "requestAuth": {"apiKey": "k"},
                })
            )
            .accepted
    );
}

#[test]
fn a_finished_run_leaves_a_new_one_free_to_start() {
    let runs = runs_with_one();
    let cancel = json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"});
    runs.control("sess_1", &cancel);
    runs.start("sess_1", "exe_2", "oft_2", "tkt_2", "prov", "3105")
        .unwrap();
}

/// Node `server-operations.ts` injects `offPeakPort` when the create or resume flag is `true` OR the workspace policy is
/// on, so a recorded `false` never beats a policy that is on. The policy answer itself stays `enabled: false` until the
/// flip.
#[test]
fn the_tools_follow_the_session_flag_and_fall_back_to_the_policy() {
    let runs = OffPeakRuns::default();
    assert!(
        !runs.tools_enabled("sess_1"),
        "off until the Host enables them"
    );
    runs.set_session_enabled("sess_1", true);
    assert!(runs.tools_enabled("sess_1"));
    runs.set_session_enabled("sess_1", false);
    assert!(
        !runs.tools_enabled("sess_1"),
        "a false flag with the policy off is off"
    );
    runs.set_policy(true);
    assert!(
        runs.tools_enabled("sess_2"),
        "a session without a flag takes the policy"
    );
    assert!(
        runs.tools_enabled("sess_1"),
        "a recorded false does not beat a policy that is on"
    );
    runs.set_policy(false);
    runs.set_session_enabled("sess_3", true);
    assert!(
        runs.tools_enabled("sess_3"),
        "a true flag wins over the policy"
    );
}

/// Fork (slice 3 layer B): the open run is found by its execution from any session (a subagent of the turn asks with its
/// own session); an ended run is not.
#[test]
fn an_open_run_is_found_by_its_execution_and_an_ended_one_is_not() {
    let runs = runs_with_one();
    assert_eq!(runs.open_session("exe_1").as_deref(), Some("sess_1"));
    assert_eq!(runs.open_session("exe_9"), None);
    let _ = runs.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"}),
    );
    assert_eq!(runs.open_session("exe_1"), None);
}

fn pending(session: &str, execution: &str) -> crate::off_peak_control::PendingRun {
    crate::off_peak_control::PendingRun {
        session: session.to_owned(),
        execution_id: execution.to_owned(),
        off_peak_task_id: "oft_1".to_owned(),
        ticket_id: "tkt_1".to_owned(),
        provider_id: "prov".to_owned(),
        provider_error_code: "3105".to_owned(),
        selection: None,
        request_auth: None,
    }
}

/// The first ticket's credentials ride in the run's input (`modelExecution.requestAuth`, Node `initial.requestAuth`):
/// the run keeps them from its turn's start, so the first request carries `X-Coding-Plan-Api-Key`.
#[test]
fn the_first_ticket_carries_the_credentials_of_the_run_input() {
    let runs = OffPeakRuns::default();
    let mut run = pending("sess_1", "exe_1");
    run.request_auth = crate::off_peak_control::supplied_auth(&json!({
        "apiKey": "jwt",
        "headers": {"X-Coding-Plan-Api-Key": "plan-key"},
    }));
    runs.admit("sess_1", "cmd_1", run).unwrap();
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
    let Poll::Ready(ticket) = runs.poll_ticket("sess_1", "exe_1") else {
        panic!("the first ticket is usable");
    };
    let auth = ticket.auth.expect("the input's credentials");
    assert_eq!(auth.api_key.unwrap().expose(), "jwt");
    assert_eq!(auth.headers[0].0, "X-Coding-Plan-Api-Key");
    assert_eq!(auth.headers[0].1.expose(), "plan-key");
}

/// Node `prepareOffPeakTurn`: an admitted off-peak input opens no run; its turn's start does. An input that is refused
/// after admission, or dropped from the queue, leaves no run and wedges nothing.
#[test]
fn admission_opens_no_run_until_its_turn_starts() {
    let runs = OffPeakRuns::default();
    runs.admit("sess_1", "cmd_1", pending("sess_1", "exe_1"))
        .unwrap();
    assert_eq!(runs.open_session("exe_1"), None, "admitted only");
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
    assert_eq!(runs.open_session("exe_1").as_deref(), Some("sess_1"));
}

#[test]
fn a_dropped_admission_does_not_block_the_next_one() {
    let runs = OffPeakRuns::default();
    runs.admit("sess_1", "cmd_dropped", pending("sess_1", "exe_1"))
        .unwrap();
    // The first input never starts (refused or dropped); a new admission is accepted and starts normally.
    runs.admit("sess_1", "cmd_2", pending("sess_1", "exe_2"))
        .unwrap();
    runs.turn_started("sess_1", "turn_2", Some("cmd_2"));
    assert_eq!(runs.open_session("exe_2").as_deref(), Some("sess_1"));
    assert_eq!(runs.open_session("exe_1"), None);
}

#[test]
fn a_turn_of_another_command_or_session_opens_nothing() {
    let runs = OffPeakRuns::default();
    runs.admit("sess_1", "cmd_1", pending("sess_1", "exe_1"))
        .unwrap();
    runs.turn_started("sess_2", "turn_x", Some("cmd_1"));
    runs.turn_started("sess_1", "turn_x", Some("cmd_other"));
    runs.turn_started("sess_1", "turn_x", None);
    assert_eq!(runs.open_session("exe_1"), None);
}

#[test]
fn an_open_run_refuses_another_admission() {
    let runs = OffPeakRuns::default();
    runs.admit("sess_1", "cmd_1", pending("sess_1", "exe_1"))
        .unwrap();
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
    assert_eq!(
        runs.admit("sess_1", "cmd_2", pending("sess_1", "exe_2")),
        Err(crate::off_peak_control::StartError::AlreadyActive)
    );
}

/// Node `waitForTicket` and `releaseIdleModelRound`: a renewal answered after its turn ended completes the run, because
/// the turn's end left no work and the Host's answer is the last thing the run was waiting for.
#[test]
fn a_renewal_answered_after_the_turn_ended_completes_the_run() {
    let runs = OffPeakRuns::default();
    runs.admit("sess_1", "cmd_1", pending("sess_1", "exe_1"))
        .unwrap();
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
    // An attempt is refused as expired and waits for the renewal; the turn ends before the Host answers.
    let Expiry::Renewing(_) = runs.expire_ticket("sess_1", "exe_1", "tkt_1") else {
        panic!("the current ticket asks for a renewal");
    };
    let _ = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Interrupted);
    let control = runs.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "replace_ticket",
            "renewalId": 1, "ticketId": "tkt_2", "requestAuth": {"apiKey": "k"}}),
    );
    assert!(control.accepted);
    assert!(
        control
            .notifications
            .iter()
            .any(|note| note["type"] == "completed"),
        "the run completes: {:?}",
        control.notifications
    );
    assert_eq!(runs.open_session("exe_1"), None);
}

/// The admission of an input is consumed by the turn of its own command and session only: another session's turn with
/// the same command id must not drop it.
#[test]
fn a_turn_of_another_session_leaves_the_admission_for_its_own_session() {
    let runs = OffPeakRuns::default();
    runs.admit("sess_1", "cmd_1", pending("sess_1", "exe_1"))
        .unwrap();
    runs.turn_started("sess_2", "turn_x", Some("cmd_1"));
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
    assert_eq!(runs.open_session("exe_1").as_deref(), Some("sess_1"));
}

fn replace_with(auth: Value) -> Value {
    json!({
        "sessionId": "sess_1", "executionId": "exe_1", "action": "replace_ticket",
        "renewalId": 1, "ticketId": "tkt_2", "requestAuth": auth,
    })
}

/// Node `ticket.requestAuth` without a key or headers: the ordinary request auth source supplies the credentials, so
/// the run must not install an empty set that suppresses it.
#[test]
fn a_renewal_with_no_key_or_headers_leaves_the_ordinary_source_its_credentials() {
    let runs = runs_with_one();
    let _ = runs.expire_ticket("sess_1", "exe_1", "tkt_1");
    assert!(runs.control("sess_1", &replace_with(json!({}))).accepted);
    let Poll::Ready(ticket) = runs.poll_ticket("sess_1", "exe_1") else {
        panic!("the renewed ticket is usable");
    };
    assert_eq!(ticket.id, "tkt_2");
    assert_eq!(ticket.auth, None);
}

/// A renewal that names `accountScope` keeps it with its credentials: every attempt refreshes the account's token
/// against that scope (Node `refreshOffPeakRequestAuth`). `apiKeyId` only routes the request, and the fork's direct
/// endpoint edition never routes, so it is accepted and carries no effect.
#[test]
fn a_renewal_keeps_the_account_scope_and_accepts_the_key_id() {
    let runs = runs_with_one();
    let _ = runs.expire_ticket("sess_1", "exe_1", "tkt_1");
    assert!(
        runs.control(
            "sess_1",
            &replace_with(json!({"apiKey": "k", "apiKeyId": "key-1", "accountScope": "scope-1"}))
        )
        .accepted
    );
    let Poll::Ready(ticket) = runs.poll_ticket("sess_1", "exe_1") else {
        panic!("the renewed ticket is usable");
    };
    let auth = ticket.auth.expect("the renewal's credentials");
    assert_eq!(auth.account_scope.as_deref(), Some("scope-1"));
    assert_eq!(auth.api_key.unwrap().expose(), "k");
}

/// A deleted session leaves no run, flag or admission behind: its attempts end and the policy is the default again.
#[test]
fn a_deleted_session_leaves_no_run_flag_or_admission_behind() {
    let runs = runs_with_one();
    runs.set_policy(false);
    runs.set_session_enabled("sess_1", true);
    runs.admit("sess_2", "cmd_9", pending("sess_2", "exe_9"))
        .unwrap();
    runs.remove_session("sess_1");
    runs.remove_session("sess_2");
    assert_eq!(runs.open_session("exe_1"), None);
    assert!(!runs.tools_enabled("sess_1"), "back to the policy");
    runs.turn_started("sess_2", "turn_9", Some("cmd_9"));
    assert_eq!(runs.open_session("exe_9"), None, "the admission is gone");
}

/// A repeat of an applied renewal is accepted with no effect, so its credentials must not replace the installed ones.
#[test]
fn a_repeated_renewal_does_not_replace_the_credentials_it_installed() {
    let runs = runs_with_one();
    let _ = runs.expire_ticket("sess_1", "exe_1", "tkt_1");
    assert!(
        runs.control("sess_1", &replace_with(json!({"apiKey": "k1"})))
            .accepted
    );
    assert!(
        runs.control("sess_1", &replace_with(json!({"apiKey": "k2"})))
            .accepted,
        "the repeat is accepted"
    );
    let Poll::Ready(ticket) = runs.poll_ticket("sess_1", "exe_1") else {
        panic!("the renewed ticket is usable");
    };
    assert_eq!(ticket.auth.unwrap().api_key.unwrap().expose(), "k1");
}

/// Ending a run tells the Host its final state: a deleted session's run sends its last notifications, not silence.
#[test]
fn removing_a_session_returns_the_run_s_final_notifications() {
    let runs = runs_with_one();
    let notes = runs.remove_session("sess_1");
    assert!(
        notes
            .iter()
            .any(|note| note["type"] == "completed" && note["outcome"] == "stopped"),
        "{notes:?}"
    );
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

fn open_run(runs: &OffPeakRuns) {
    runs.admit("sess_1", "cmd_1", pending("sess_1", "exe_1"))
        .unwrap();
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
}

fn work(running: bool, notifying: bool) -> OffPeakAgentWork {
    OffPeakAgentWork { running, notifying }
}

/// Node `lifecycle.workChanged` fed by `readWork` (background tasks and their notifications): the main turn's end alone
/// completes nothing; the run waits in `waiting_background` until the background work and its notice are gone, then
/// releases its ticket and completes. Event order: waiting_background, completed, ticket_released, completed.
#[test]
fn a_run_waits_for_its_background_agents_and_completes_when_they_drain() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let notes = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    assert!(
        notes.is_empty(),
        "the main turn's end completes nothing: {notes:?}"
    );
    assert!(runs.has_open_run("sess_1"));
    let notes = runs.apply_work("sess_1", "exe_1", work(true, false), false);
    assert_eq!(kinds(&notes), ["state:waiting_background"]);
    // The agent ended: its notice is not committed yet, so the run still waits (no new event).
    assert!(
        runs.apply_work("sess_1", "exe_1", work(false, true), false)
            .is_empty()
    );
    // Committed, but the session now runs a turn for it: the run is running again.
    let notes = runs.apply_work("sess_1", "exe_1", work(false, false), true);
    assert_eq!(kinds(&notes), ["state:running_idle"]);
    let notes = runs.apply_work("sess_1", "exe_1", work(false, false), false);
    assert_eq!(
        kinds(&notes),
        ["state:completed", "ticket_released", "completed"]
    );
    assert_eq!(notes[1]["ticketId"], "tkt_1");
    assert_eq!(notes[2]["outcome"], "succeeded");
    assert!(!runs.has_open_run("sess_1"));
}

#[test]
fn a_turn_that_leaves_no_work_completes_at_the_next_read() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let _ = runs.turn_finished(
        "sess_1",
        "turn_1",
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

/// A read for a run that is gone or for another execution changes nothing.
#[test]
fn a_read_of_another_execution_changes_nothing() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let _ = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    assert!(
        runs.apply_work("sess_1", "exe_other", work(false, false), false)
            .is_empty()
    );
    assert!(
        runs.apply_work("sess_2", "exe_1", work(false, false), false)
            .is_empty()
    );
    assert!(runs.has_open_run("sess_1"));
}

/// The Host's renewal answer is judged by the last read of the work: a run kept open by a background agent stays open.
#[test]
fn a_renewal_answered_while_an_agent_runs_keeps_the_run_open() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let _ = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    let _ = runs.apply_work("sess_1", "exe_1", work(true, false), false);
    let Expiry::Renewing(_) = runs.expire_ticket("sess_1", "exe_1", "tkt_1") else {
        panic!("the current ticket asks for a renewal");
    };
    let control = runs.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "replace_ticket",
            "renewalId": 1, "ticketId": "tkt_2", "requestAuth": {"apiKey": "k"}}),
    );
    assert!(control.accepted);
    assert!(
        !control
            .notifications
            .iter()
            .any(|note| note["type"] == "completed")
    );
    assert!(runs.has_open_run("sess_1"));
}

/// Node `ticketExpired`: the run enters `waiting_ticket` and asks the Host for a renewal, in that order; the Host's answer
/// returns it to its work state and releases the replaced ticket.
#[test]
fn an_expired_ticket_puts_the_run_in_waiting_ticket_until_the_host_answers() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let Expiry::Renewing(notes) = runs.expire_ticket("sess_1", "exe_1", "tkt_1") else {
        panic!("the current ticket asks for a renewal");
    };
    assert_eq!(kinds(&notes), ["state:waiting_ticket", "ticket_needed"]);
    assert_eq!(notes[1]["renewalId"], 1);
    assert_eq!(notes[1]["expiredTicketId"], "tkt_1");
    let control = runs.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "replace_ticket",
            "renewalId": 1, "ticketId": "tkt_2", "requestAuth": {"apiKey": "k"}}),
    );
    assert!(control.accepted);
    assert_eq!(
        kinds(&control.notifications),
        ["ticket_released", "state:running_idle"]
    );
}

/// Node `acceptOffPeakUserTakeover`: a user input that applies its own model selection takes the open run over. The
/// notifications are `user_takeover` then `running_user`; the run's turn keeps its ticket until it ends (its round is
/// open), then the ticket is released and the run completes once nothing is left.
#[test]
fn a_user_input_with_its_own_model_takes_the_open_run_over() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let user = rust_cli_kernel_api::testing::selection();
    let notes = runs.take_over("sess_1", user.clone());
    assert_eq!(kinds(&notes), ["user_takeover", "state:running_user"]);
    assert_eq!(runs.user_selection("sess_1", "exe_1"), Some(user));
    assert_eq!(runs.user_selection("sess_1", "exe_other"), None);
    assert!(
        matches!(runs.poll_ticket("sess_1", "exe_1"), Poll::Ready(_)),
        "the open round still uses its ticket"
    );
    // A second takeover has no effect.
    assert!(
        runs.take_over("sess_1", rust_cli_kernel_api::testing::selection())
            .is_empty()
    );
    let notes = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    assert_eq!(kinds(&notes), ["ticket_released"]);
    assert!(
        matches!(runs.poll_ticket("sess_1", "exe_1"), Poll::Ended),
        "no round is left: a later request cannot use the ticket"
    );
    let notes = runs.apply_work("sess_1", "exe_1", work(false, false), false);
    assert_eq!(kinds(&notes), ["state:completed", "completed"]);
    assert_eq!(notes[1]["outcome"], "succeeded");
}

#[test]
fn a_takeover_without_an_open_run_changes_nothing() {
    let runs = OffPeakRuns::default();
    let user = rust_cli_kernel_api::testing::selection();
    assert!(runs.take_over("sess_1", user.clone()).is_empty());
    open_run(&runs);
    let _ = runs.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"}),
    );
    assert!(runs.take_over("sess_1", user).is_empty());
    assert_eq!(runs.user_selection("sess_1", "exe_1"), None);
}

/// A takeover with a pending renewal ends it: the Host's later answer is refused.
#[test]
fn a_takeover_refuses_the_renewal_it_overtook() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let Expiry::Renewing(_) = runs.expire_ticket("sess_1", "exe_1", "tkt_1") else {
        panic!("the current ticket asks for a renewal");
    };
    let _ = runs.take_over("sess_1", rust_cli_kernel_api::testing::selection());
    let control = runs.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "replace_ticket",
            "renewalId": 1, "ticketId": "tkt_2", "requestAuth": {"apiKey": "k"}}),
    );
    assert!(!control.accepted);
}

/// Node reads the session's current selection every time (turn-model.ts, subagent.ts): after a takeover, the user's next
/// model replaces the first one, with no second `user_takeover`.
#[test]
fn the_latest_selection_of_a_taken_over_run_wins() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let mut b = rust_cli_kernel_api::testing::selection();
    b.model = "model-b".to_owned();
    let mut c = rust_cli_kernel_api::testing::selection();
    c.model = "model-c".to_owned();
    assert_eq!(
        kinds(&runs.take_over("sess_1", b.clone())),
        ["user_takeover", "state:running_user"]
    );
    assert_eq!(runs.user_selection("sess_1", "exe_1"), Some(b));
    assert!(runs.take_over("sess_1", c.clone()).is_empty());
    assert_eq!(runs.user_selection("sess_1", "exe_1"), Some(c));
}

/// Node `runExploreAgent` + `createChildBinding`: the child's model and ticket are one step. Before a takeover a child
/// gets the run's model and a ticket (and holds a round); after it, the user's latest model and no ticket; an ended run
/// binds nothing.
#[test]
fn a_child_is_bound_to_the_models_and_ticket_of_one_snapshot() {
    let runs = OffPeakRuns::default();
    let run_model = rust_cli_kernel_api::testing::selection();
    let mut queued = pending("sess_1", "exe_1");
    queued.selection = Some(run_model.clone());
    runs.admit("sess_1", "cmd_1", queued).unwrap();
    assert!(runs.bind_child("sess_1").is_none(), "not open yet");
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
    assert!(runs.bind_child("sess_other").is_none());
    let before = runs.bind_child("sess_1").expect("an open run binds");
    assert!(before.ticketed);
    assert_eq!(before.execution, "exe_1");
    assert_eq!(before.selection, Some(run_model));
    let mut user = rust_cli_kernel_api::testing::selection();
    user.model = "user-model".to_owned();
    let _ = runs.take_over("sess_1", user.clone());
    let after = runs.bind_child("sess_1").expect("a user-owned run binds");
    assert!(!after.ticketed);
    assert_eq!(after.selection, Some(user));
}

/// Node `runExploreAgent`: the run's selection overrides a subagent's own model while the run is open. The probe holds
/// no round, so asking never changes the run.
#[test]
fn the_probe_sees_an_open_runs_selection_and_holds_no_round() {
    let runs = OffPeakRuns::default();
    assert!(!runs.overrides_child_selection("sess_1"), "no run");
    let mut queued = pending("sess_1", "exe_1");
    queued.selection = Some(rust_cli_kernel_api::testing::selection());
    runs.admit("sess_1", "cmd_1", queued).unwrap();
    assert!(!runs.overrides_child_selection("sess_1"), "not open yet");
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
    assert!(!runs.overrides_child_selection("sess_other"));
    for _ in 0..3 {
        assert!(runs.overrides_child_selection("sess_1"));
    }
    // A held round would keep the run open after its main turn ends; three probes held none.
    let _ = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    let notes = runs.apply_work("sess_1", "exe_1", work(false, false), false);
    assert_eq!(
        kinds(&notes),
        ["state:completed", "ticket_released", "completed"],
        "the probe held a round"
    );
    assert!(!runs.overrides_child_selection("sess_1"), "terminal");
}

/// A run whose input named no model overrides nothing; once the user took it over, their selection does; a cancelled
/// run overrides nothing.
#[test]
fn the_probe_follows_the_owner_of_the_selection() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    assert!(!runs.overrides_child_selection("sess_1"), "no run model");
    let mut user = rust_cli_kernel_api::testing::selection();
    user.model = "user-model".to_owned();
    let _ = runs.take_over("sess_1", user);
    assert!(runs.overrides_child_selection("sess_1"));

    let runs = OffPeakRuns::default();
    let mut queued = pending("sess_1", "exe_1");
    queued.selection = Some(rust_cli_kernel_api::testing::selection());
    runs.admit("sess_1", "cmd_1", queued).unwrap();
    runs.turn_started("sess_1", "turn_1", Some("cmd_1"));
    let _ = runs.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"}),
    );
    assert!(!runs.overrides_child_selection("sess_1"), "cancelled");
}

/// The child that was bound before a takeover keeps its ticket through it (it holds a round of the run), and the ticket
/// is released with the child's last round.
#[test]
fn a_child_bound_before_a_takeover_keeps_its_ticket_until_it_ends() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    assert!(runs.bind_child("sess_1").expect("bound").ticketed);
    let _ = runs.take_over("sess_1", rust_cli_kernel_api::testing::selection());
    // The main turn ends and releases its own round; the child's round keeps the ticket.
    let notes = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    assert!(kinds(&notes).is_empty(), "{notes:?}");
    assert!(matches!(
        runs.poll_ticket("sess_1", "exe_1"),
        Poll::Ready(_)
    ));
    // The child is a background agent of the run, so the run is still waiting when its round is released.
    let _ = runs.apply_work("sess_1", "exe_1", work(true, false), false);
    let notes = runs.release_child_round("sess_1", "exe_1");
    assert_eq!(kinds(&notes), ["ticket_released"]);
    assert!(matches!(runs.poll_ticket("sess_1", "exe_1"), Poll::Ended));
}

/// Node `retainTitleModelContext`: a title of a run the user took over is an ordinary request (no ticket, no round).
#[test]
fn a_user_owned_run_binds_no_title() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let _ = runs.take_over("sess_1", rust_cli_kernel_api::testing::selection());
    assert!(runs.bind_title("sess_1", "exe_1").is_none());
}

#[test]
fn an_ended_run_binds_no_child() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    let _ = runs.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"}),
    );
    assert!(runs.bind_child("sess_1").is_none());
}

/// A subagent of a user-owned run is sent on no ticket (Node `createChildBinding`).
#[test]
fn a_user_owned_run_gives_its_children_no_ticket() {
    let runs = OffPeakRuns::default();
    open_run(&runs);
    assert_eq!(runs.open_session("exe_1").as_deref(), Some("sess_1"));
    let _ = runs.take_over("sess_1", rust_cli_kernel_api::testing::selection());
    assert_eq!(runs.open_session("exe_1"), None);
    assert!(
        runs.has_open_run("sess_1"),
        "the run is still open, so its guard holds"
    );
}

/// The handle double of [`refresh_work_reads_the_agents_and_the_session`]: fixed answers for the two reads.
struct WorkHandle {
    id: rust_cli_kernel_api::ids::SessionId,
    agents: OffPeakAgentWork,
    busy: bool,
}

#[async_trait::async_trait]
impl rust_cli_kernel_api::testing::HandleOverride for WorkHandle {
    fn id(&self) -> &rust_cli_kernel_api::ids::SessionId {
        &self.id
    }

    async fn send(
        &self,
        _command: rust_cli_kernel_api::session_api::CommandEnvelope,
    ) -> rust_cli_kernel_api::session_api::Ack {
        panic!("no command expected")
    }

    fn subscribe(
        &self,
        _after: Option<u64>,
    ) -> futures_util::stream::BoxStream<'static, rust_cli_kernel_api::session_api::SequencedEvent>
    {
        panic!("no subscription expected")
    }

    async fn view(
        &self,
    ) -> Result<
        rust_cli_kernel_api::session_api::SessionView,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        panic!("the work is read through busy")
    }

    async fn busy(&self) -> Result<bool, rust_cli_kernel_api::session_api::KernelError> {
        Ok(self.busy)
    }

    async fn off_peak_work(&self, execution: &str) -> OffPeakAgentWork {
        assert_eq!(execution, "exe_1");
        self.agents
    }
}

/// The read feeds the run: the agents' work of the run's execution and the session's busy answer (Node
/// `hasActiveOrQueuedTurnWork`). A session that is busy keeps the run running.
#[tokio::test]
async fn refresh_work_reads_the_agents_and_the_session() {
    use rust_cli_kernel_api::session_api::SessionHandle;
    let handle = |agents, busy| -> Box<dyn SessionHandle> {
        Box::new(WorkHandle {
            id: rust_cli_kernel_api::ids::SessionId::new("sess_1"),
            agents,
            busy,
        })
    };
    let runs = OffPeakRuns::default();
    // No run: nothing is read, nothing is said.
    assert!(
        runs.refresh_work("sess_1", handle(work(false, false), false).as_ref())
            .await
            .is_empty()
    );
    open_run(&runs);
    let _ = runs.turn_finished("sess_1", "turn_1", &TurnOutcome::Success);
    let notes = runs
        .refresh_work("sess_1", handle(work(true, false), false).as_ref())
        .await;
    assert_eq!(kinds(&notes), ["state:waiting_background"]);
    let notes = runs
        .refresh_work("sess_1", handle(work(false, false), true).as_ref())
        .await;
    assert_eq!(kinds(&notes), ["state:running_idle"]);
    let notes = runs
        .refresh_work("sess_1", handle(work(false, false), false).as_ref())
        .await;
    assert_eq!(
        kinds(&notes),
        ["state:completed", "ticket_released", "completed"]
    );
}
