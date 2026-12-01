//! The off-peak lifecycle: state, ticket renewal, takeover, cancel and completion (Node `off-peak/lifecycle.ts`).
use super::*;

fn idle() -> WorkSnapshot {
    WorkSnapshot::default()
}

fn running() -> WorkSnapshot {
    WorkSnapshot {
        main_running: true,
        ..WorkSnapshot::default()
    }
}

fn background() -> WorkSnapshot {
    WorkSnapshot {
        background_running: true,
        ..WorkSnapshot::default()
    }
}

#[test]
fn the_state_follows_the_work_and_completes_when_nothing_is_left() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    assert_eq!(life.state(), State::RunningIdle);
    life.work_changed(running());
    assert_eq!(life.state(), State::RunningIdle);
    life.main_ended(Outcome::Succeeded);
    life.work_changed(background());
    assert_eq!(life.state(), State::WaitingBackground);
    life.work_changed(idle());
    assert!(life.terminal());
    assert_eq!(
        life.drain_events(),
        vec![
            Event::StateChanged(State::WaitingBackground),
            Event::StateChanged(State::Completed),
            // Node `releaseUnusedTicket` runs on completion too.
            Event::TicketReleased {
                ticket_id: "tkt_1".to_owned()
            },
            Event::Completed {
                outcome: Outcome::Succeeded
            },
        ]
    );
}

#[test]
fn an_expired_ticket_asks_once_and_the_renewal_id_is_stable() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    life.work_changed(running());
    let renewal = life.ticket_expired("tkt_1").expect("a renewal");
    assert_eq!(life.state(), State::WaitingTicket);
    assert_eq!(life.ticket_expired("tkt_1"), Some(renewal));
    assert_eq!(
        life.drain_events(),
        vec![
            Event::StateChanged(State::WaitingTicket),
            Event::TicketNeeded {
                renewal_id: renewal,
                expired_ticket_id: "tkt_1".to_owned(),
            },
        ]
    );
    // A ticket that is not the current one is not renewed.
    assert_eq!(life.ticket_expired("old"), None);
}

#[test]
fn replacing_the_ticket_releases_the_old_one_and_is_idempotent() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    life.work_changed(running());
    let renewal = life.ticket_expired("tkt_1").unwrap();
    life.drain_events();
    assert!(life.replace_ticket(renewal, "tkt_2", running()));
    assert_eq!(life.state(), State::RunningIdle);
    assert_eq!(life.ticket_id(), Some("tkt_2"));
    assert_eq!(
        life.drain_events(),
        vec![
            Event::TicketReleased {
                ticket_id: "tkt_1".to_owned()
            },
            Event::StateChanged(State::RunningIdle),
        ]
    );
    // The same answer again (a lost reply) is accepted without another effect.
    assert!(life.replace_ticket(renewal, "tkt_2", running()));
    assert!(life.drain_events().is_empty());
}

#[test]
fn a_stale_or_unknown_renewal_is_refused() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    life.work_changed(running());
    assert!(life.retain_idle_model_round());
    let renewal = life.ticket_expired("tkt_1").unwrap();
    assert!(!life.replace_ticket(renewal + 1, "tkt_2", running()));
    assert!(!life.replace_ticket(renewal, "tkt_1", running()));
    assert_eq!(life.state(), State::WaitingTicket);
    assert_eq!(life.pending_renewal, Some(renewal));
    assert_eq!(life.idle_model_rounds, 1);
    assert!(life.replace_ticket(renewal, "tkt_2", idle()));
    assert!(
        !life.terminal(),
        "the invalid answers did not lose the open round"
    );
    assert!(life.ticket_ready(), "the valid retry is usable");
    life.release_idle_model_round(idle());
    assert!(life.terminal(), "the last round release completes the run");
}

/// A renewal answered after the run's work ended is judged by the real facts: nothing is left, so the run completes
/// instead of resuming as if its turn were still running.
#[test]
fn a_renewal_answered_after_the_work_ended_completes_the_run() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    assert!(life.retain_idle_model_round());
    life.main_ended(Outcome::Succeeded);
    assert_eq!(life.ticket_expired("tkt_1"), Some(1));
    life.release_idle_model_round(idle());
    assert_eq!(life.state(), State::WaitingTicket);
    assert!(life.replace_ticket(1, "tkt_2", idle()));
    assert!(life.terminal(), "no work is left once the renewal is in");
    assert_eq!(life.state(), State::Completed);
    assert_eq!(life.pending_renewal, None);
    assert_eq!(life.idle_model_rounds, 0);
    assert_eq!(life.ticket_id(), None);
    assert!(!life.ticket_ready());
    assert_eq!(life.ticket_expired("tkt_2"), None);
}

#[test]
fn an_idle_model_round_keeps_the_run_open_until_released() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    life.work_changed(running());
    assert!(life.retain_idle_model_round());
    life.main_ended(Outcome::Failed);
    life.work_changed(idle());
    assert!(!life.terminal(), "a model round still holds the run");
    life.release_idle_model_round(idle());
    assert!(life.terminal());
    assert!(life.drain_events().contains(&Event::Completed {
        outcome: Outcome::Failed
    }));
}

#[test]
fn cancel_stops_the_run_once_and_refuses_later_renewals() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    life.work_changed(running());
    assert!(life.retain_idle_model_round());
    let renewal = life.ticket_expired("tkt_1").unwrap();
    life.drain_events();
    life.cancel();
    life.cancel();
    assert_eq!(life.state(), State::Cancelled);
    assert!(life.terminal());
    assert_eq!(life.pending_renewal, None);
    assert_eq!(life.idle_model_rounds, 0);
    assert_eq!(life.ticket_id(), None);
    assert!(!life.ticket_ready());
    assert_eq!(life.ticket_expired("tkt_1"), None);
    assert!(!life.replace_ticket(renewal, "tkt_2", running()));
    let events = life.drain_events();
    assert_eq!(
        events,
        vec![
            Event::StateChanged(State::Cancelled),
            Event::TicketReleased {
                ticket_id: "tkt_1".to_owned()
            },
            Event::Completed {
                outcome: Outcome::Stopped
            },
        ]
    );
}

#[test]
fn a_completed_run_is_not_reopened_by_work() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    life.work_changed(idle());
    assert!(life.terminal());
    life.work_changed(running());
    assert_eq!(life.state(), State::Completed);
}

/// Node `takeOver` (off-peak-lifecycle.test.ts): the user's takeover keeps the ticket while a model round of the run is
/// open, refuses a late renewal, and releases the ticket once the round is released, exactly once.
#[test]
fn a_takeover_keeps_the_ticket_of_an_open_round_and_refuses_late_renewals() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    assert!(life.retain_idle_model_round());
    life.drain_events();
    life.take_over(background());
    assert!(life.owned_by_user());
    assert_eq!(life.state(), State::RunningUser);
    assert_eq!(
        life.drain_events(),
        vec![Event::UserTakeover, Event::StateChanged(State::RunningUser)]
    );
    assert_eq!(life.ticket_expired("tkt_1"), None);
    assert!(!life.replace_ticket(1, "late", background()));
    assert!(
        !life.retain_idle_model_round(),
        "a user-owned run takes no new round"
    );
    life.release_idle_model_round(background());
    life.release_idle_model_round(background());
    assert_eq!(
        life.drain_events(),
        vec![Event::TicketReleased {
            ticket_id: "tkt_1".to_owned()
        }],
        "released once, and the run is not complete while background work remains"
    );
    assert_eq!(life.state(), State::RunningUser);
}

/// A takeover while the run waits for a renewal ends the wait: the old answer cannot take the run back.
#[test]
fn a_takeover_while_waiting_for_a_renewal_ends_the_wait() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    assert!(life.retain_idle_model_round());
    let renewal = life.ticket_expired("tkt_1").expect("a renewal");
    life.drain_events();
    life.take_over(running());
    assert!(!life.replace_ticket(renewal, "late", running()));
    assert_eq!(life.state(), State::RunningUser);
    assert!(
        !life.ticket_ready(),
        "the held round does not make a user-owned run's ticket usable while a renewal was pending"
    );
}

/// With no round open and no work left, the takeover releases the ticket and completes the run in Node's order.
#[test]
fn a_takeover_with_nothing_left_completes_the_run() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    life.take_over(idle());
    assert_eq!(
        life.drain_events(),
        vec![
            Event::UserTakeover,
            Event::TicketReleased {
                ticket_id: "tkt_1".to_owned()
            },
            Event::StateChanged(State::Completed),
            Event::Completed {
                outcome: Outcome::Succeeded
            },
        ]
    );
}

#[test]
fn a_takeover_is_idempotent_and_never_reopens_a_finished_run() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    life.work_changed(running());
    life.take_over(running());
    life.drain_events();
    life.take_over(running());
    assert!(life.drain_events().is_empty());
    life.cancel();
    life.drain_events();
    life.take_over(running());
    assert!(life.drain_events().is_empty());
    assert_eq!(life.state(), State::Cancelled);
}

/// Node `waitForTicket`: a user-owned run's ticket is usable only by a round that is still open.
#[test]
fn a_user_owned_run_s_ticket_is_ready_only_for_an_open_round() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    assert!(life.retain_idle_model_round());
    life.take_over(running());
    assert!(life.ticket_ready());
    life.release_idle_model_round(running());
    assert!(!life.ticket_ready());
}

/// Node `workChanged`: a user-owned run reports `running_user` for as long as it has work, before and after.
#[test]
fn a_user_owned_run_stays_in_running_user_until_it_completes() {
    let mut life = OffPeakLifecycle::new("tkt_1");
    assert!(life.retain_idle_model_round());
    life.take_over(running());
    life.work_changed(background());
    life.work_changed(running());
    assert_eq!(life.state(), State::RunningUser);
    life.release_idle_model_round(idle());
    assert_eq!(life.state(), State::Completed);
}
