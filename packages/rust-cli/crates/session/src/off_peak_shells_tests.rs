//! Fork (slice 3 layer B): an unreadable shell ledger never makes the user's own commands the run's, and a cancel stops
//! the run's own running turn.

use std::sync::Arc;

use rust_cli_kernel_api::agents::OffPeakAgentWork;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::session_api::{SessionHandle, TurnOutcome};
use rust_cli_kernel_api::testing::{NoticeEnvironment, shell_notice};

use super::off_peak_tests::{gated, is_listed, submit_run, until_started};
use crate::test_support::Setup;

use super::*;

/// The baseline read at the run's turn start fails: the baseline stays unknown and nothing is adopted until a read works.
/// The commands that existed before the run are then never tagged, so a cancel leaves them alone.
#[tokio::test]
async fn a_failed_baseline_read_never_tags_the_users_commands() {
    let env = Arc::new(NoticeEnvironment::default());
    let id = SessionId::new("sess_1");
    env.run_in(id.clone(), shell_notice(1, "old"));
    let turn = gated(1);
    let mut setup = Setup::new(turn.gated.clone());
    setup.set_machine(rust_cli_kernel_api::testing::machine(env.clone()));
    let built = setup.build().await;
    let session = &built.session;
    let mut events = session.subscribe(Some(0));
    env.fail_next_shell_states(1);
    session.send(submit_run("c1", "exe_1")).await;
    until_started(&mut events).await;
    turn.gate.notify_one();
    until_finished(&mut events, 1).await;
    assert_eq!(
        session.off_peak_work("exe_1").await,
        OffPeakAgentWork::default()
    );
    session.off_peak_cancel("exe_1").await;
    assert!(
        is_listed(&env, "old").await,
        "the user's command is not the run's"
    );
}

/// The last adoption at the turn's end fails: the baseline is kept, so a later read still tags the command the turn started.
#[tokio::test]
async fn a_failed_final_adoption_keeps_the_baseline_for_a_later_read() {
    let env = Arc::new(NoticeEnvironment::default());
    let id = SessionId::new("sess_1");
    let turn = gated(1);
    let mut setup = Setup::new(turn.gated.clone());
    setup.set_machine(rust_cli_kernel_api::testing::machine(env.clone()));
    let built = setup.build().await;
    let session = &built.session;
    let mut events = session.subscribe(Some(0));
    session.send(submit_run("c1", "exe_1")).await;
    until_started(&mut events).await;
    env.run_in(id, shell_notice(2, "new"));
    env.fail_next_shell_states(1);
    turn.gate.notify_one();
    until_finished(&mut events, 1).await;
    assert_eq!(
        session.off_peak_work("exe_1").await,
        OffPeakAgentWork {
            running: true,
            notifying: false
        },
        "the command started before the failed read is still the run's"
    );
}

/// Node `cancel` stops the foreground turn when it is the run's: the run's own running turn is interrupted, and a cancel of
/// another run leaves a turn alone.
#[tokio::test]
async fn a_cancel_interrupts_the_runs_own_turn_only() {
    let turn = gated(2);
    let mut setup = Setup::new(turn.gated.clone());
    setup.set_machine(rust_cli_kernel_api::testing::machine(Arc::new(
        NoticeEnvironment::default(),
    )));
    let built = setup.build().await;
    let session = &built.session;
    let mut events = session.subscribe(Some(0));
    session.send(submit_run("c1", "exe_1")).await;
    until_started(&mut events).await;
    session.off_peak_cancel("exe_9").await;
    session.off_peak_cancel("exe_1").await;
    let seen = until_finished(&mut events, 1).await;
    assert!(seen.iter().any(|event| matches!(
        event,
        KernelEvent::TurnFinished {
            outcome: TurnOutcome::Interrupted,
            ..
        }
    )));
}

/// An ended baseline (its last adoption failed) does not outlive the next turn: a command an ordinary turn starts later is
/// never tagged as the old run's, so a cancel of that run leaves it alone.
#[tokio::test]
async fn an_ended_baseline_is_dropped_when_an_ordinary_turn_starts() {
    let env = Arc::new(NoticeEnvironment::default());
    let turn = gated(2);
    let mut setup = Setup::new(turn.gated.clone());
    setup.set_machine(rust_cli_kernel_api::testing::machine(env.clone()));
    let built = setup.build().await;
    let session = &built.session;
    let mut events = session.subscribe(Some(0));
    session.send(submit_run("c1", "exe_1")).await;
    until_started(&mut events).await;
    // Every read of the turn's end fails, whichever reads there are.
    env.fail_next_shell_states(1000);
    turn.gate.notify_one();
    until_finished(&mut events, 1).await;
    env.fail_next_shell_states(0);
    // The ordinary turn starts a command (it is listed from the turn's start on) and ends: its end must not adopt it.
    env.run_in(SessionId::new("sess_1"), shell_notice(5, "mine"));
    session
        .send(crate::test_support::submit("c2", "plain"))
        .await;
    until_finished(&mut events, 1).await;
    session.off_peak_cancel("exe_1").await;
    assert!(
        is_listed(&env, "mine").await,
        "a command of an ordinary turn is not the cancelled run's"
    );
}
