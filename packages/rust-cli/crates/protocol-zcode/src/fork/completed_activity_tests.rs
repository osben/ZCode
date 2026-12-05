//! Fork: `completedActivityCount` rules (specs/fork-rust-activity-summary.md; Node `00-tool-change-chain.md`,
//! "Activity 成功总数").

use super::*;
use rust_cli_kernel_api::ids::SessionId;

fn seeded(
    runs: &[(&str, &str, i64)],
    workflow_children: &[&str],
    children: &[(&str, &str)],
) -> CompletedActivity {
    let mut count = CompletedActivity::default();
    count.seed(Some(Seed {
        runs: runs
            .iter()
            .map(|(id, status, sequence)| ((*id).to_owned(), (*status).to_owned(), *sequence))
            .collect(),
        workflow_children: workflow_children
            .iter()
            .map(|id| (*id).to_owned())
            .collect(),
        children: children
            .iter()
            .map(|(id, status)| ((*id).to_owned(), (*status).to_owned()))
            .collect(),
        cut: Vec::new(),
    }));
    count
}

#[test]
fn a_fresh_session_counts_zero() {
    assert_eq!(CompletedActivity::default().count(), Some(0));
}

#[test]
fn an_unreadable_history_is_null_until_a_new_seed() {
    let mut count = CompletedActivity::default();
    count.seed(None);
    assert_eq!(count.count(), None);
    count.child("c1", Some("success"));
    assert_eq!(
        count.count(),
        None,
        "live facts do not turn a partial history into a total"
    );
    count.seed(Some(Seed {
        children: vec![("c1".to_owned(), "success".to_owned())],
        ..Seed::default()
    }));
    assert_eq!(count.count(), Some(1));
}

#[test]
fn nine_successes_then_failed_or_stopped_ones_still_give_nine() {
    let runs: Vec<(String, &str, i64)> = (0..9)
        .map(|index| (format!("run_{index}"), "completed", 3))
        .collect();
    let runs: Vec<(&str, &str, i64)> = runs
        .iter()
        .map(|(id, status, seq)| (id.as_str(), *status, *seq))
        .collect();
    let mut count = seeded(&runs, &[], &[]);
    count.run("run_failed", "failed", 4);
    count.run("run_stopped", "cancelled", 4);
    count.child("c_failed", Some("failed"));
    count.child("c_killed", Some("cancelled"));
    assert_eq!(count.count(), Some(9));
}

#[test]
fn successes_above_the_hundred_preview_are_all_counted() {
    let children: Vec<(String, &str)> = (0..105)
        .map(|index| (format!("child_{index}"), "success"))
        .collect();
    let children: Vec<(&str, &str)> = children
        .iter()
        .map(|(id, status)| (id.as_str(), *status))
        .collect();
    assert_eq!(seeded(&[], &[], &children).count(), Some(105));
}

#[test]
fn a_resumed_run_leaves_the_count_until_it_completes_again() {
    let mut count = seeded(&[("run_a", "completed", 5)], &[], &[]);
    count.run("run_a", "running", 6);
    assert_eq!(count.count(), Some(0));
    count.run("run_a", "completed", 9);
    assert_eq!(count.count(), Some(1));
}

#[test]
fn a_resumed_child_leaves_the_count_until_it_succeeds_again() {
    let mut count = seeded(&[], &[], &[("c1", "success")]);
    count.child("c1", None);
    assert_eq!(count.count(), Some(0));
    count.child("c1", Some("success"));
    assert_eq!(count.count(), Some(1));
}

#[test]
fn repeated_events_do_not_add_up() {
    let mut count = CompletedActivity::default();
    for _ in 0..3 {
        count.run("run_a", "completed", 7);
        count.child("c1", Some("success"));
    }
    assert_eq!(count.count(), Some(2));
}

#[test]
fn an_older_run_fact_does_not_overwrite_a_newer_one() {
    // A live delta can land before the cold seed that was read earlier.
    let mut count = CompletedActivity::default();
    count.run("run_a", "running", 8);
    count.seed(Some(Seed {
        runs: vec![("run_a".to_owned(), "completed".to_owned(), 5)],
        ..Seed::default()
    }));
    assert_eq!(count.count(), Some(0));
    count.run("run_a", "completed", 7);
    assert_eq!(
        count.count(),
        Some(0),
        "a delta older than the known one is ignored"
    );
}

#[test]
fn workflow_actor_sessions_are_not_counted_as_subagents() {
    let mut count = seeded(
        &[("run_a", "completed", 2)],
        &["actor_1"],
        &[("actor_1", "success"), ("c1", "success")],
    );
    assert_eq!(count.count(), Some(2), "the run and the standalone child");
    count.workflow_child("actor_2");
    count.child("actor_2", Some("success"));
    assert_eq!(count.count(), Some(2));
}

#[test]
fn a_reseed_replaces_the_child_outcomes() {
    // A rewind re-reads the active branch: a child whose launch was cut is gone.
    let mut count = seeded(&[], &[], &[("c1", "success"), ("c2", "success")]);
    count.seed(Some(Seed {
        children: vec![("c1".to_owned(), "success".to_owned())],
        ..Seed::default()
    }));
    assert_eq!(count.count(), Some(1));
}

fn table_entry(
    child: &str,
    status: rust_cli_kernel_api::panels::SubagentStatus,
    execution: u64,
) -> SubagentEntry {
    SubagentEntry {
        execution_id: String::new(),
        execution,
        previous: None,
        agent: rust_cli_kernel_api::ids::AgentId::new(format!("agent_{child}")),
        child: SessionId::new(child),
        agent_type: "Explore".to_owned(),
        description: "scan".to_owned(),
        status,
        background: true,
        waiting: false,
        elapsed_ms: 1,
        ended_ago_ms: None,
        version: 1,
        owner: None,
        activity: None,
        parked: false,
        machine: rust_cli_kernel_api::ids::MachineName::primary(),
    }
}

#[test]
fn a_cut_child_stays_out_for_its_cut_execution_and_a_newer_one_lifts_it() {
    use rust_cli_kernel_api::panels::SubagentStatus::{Completed, Running};
    // Rewind: the kernel table still holds a child whose launch the rewind removed, still running.
    let mut count = seeded(&[], &[], &[("c1", "success"), ("c2", "success")]);
    count.seed(Some(Seed {
        children: vec![("c1".to_owned(), "success".to_owned())],
        cut: vec![("c2".to_owned(), 3)],
        ..Seed::default()
    }));
    count.table(&[table_entry("c2", Running, 3)]);
    count.table(&[
        table_entry("c2", Running, 3),
        table_entry("c1", Completed, 1),
    ]);
    count.table(&[table_entry("c2", Completed, 3)]);
    assert_eq!(
        count.count(),
        Some(1),
        "the same execution finishing does not count"
    );
    count.table(&[table_entry("c2", Running, 4)]);
    count.table(&[table_entry("c2", Completed, 4)]);
    assert_eq!(count.count(), Some(2), "a newer execution is a resume");
}

#[test]
fn the_next_seed_replaces_the_cut_ids() {
    let mut count = CompletedActivity::default();
    count.seed(Some(Seed {
        cut: vec![("c2".to_owned(), 0)],
        ..Seed::default()
    }));
    count.seed(Some(Seed::default()));
    count.child("c2", Some("success"));
    assert_eq!(count.count(), Some(1));
}

#[test]
fn a_cold_open_with_history_is_null_until_seeded_and_an_empty_one_is_zero() {
    assert_eq!(CompletedActivity::opened(true).count(), None);
    assert_eq!(CompletedActivity::opened(false).count(), Some(0));
}

#[test]
fn a_lost_child_is_a_directory_entry_and_not_an_ended_preview() {
    use crate::fork::subagents::{EndedOutcome, Outcomes};
    let outcome = |child: &str, status: &str| EndedOutcome {
        child: child.to_owned(),
        status: status.to_owned(),
        ended_at: 5,
        completed_at: None,
        item: serde_json::json!({"childSessionId": child, "status": status}),
    };
    let outcomes = Outcomes {
        ended: vec![outcome("c_ok", "success"), outcome("c_lost", "lost")],
        cut: Vec::new(),
        settled: vec!["c_ok".to_owned(), "c_lost".to_owned()],
    };
    let (children, ended) = manifest_seed(&outcomes);
    assert_eq!(children, ["c_ok", "c_lost"]);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["childSessionId"], "c_ok");
}
