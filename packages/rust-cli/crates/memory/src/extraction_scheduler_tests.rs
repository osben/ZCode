use super::*;
use crate::extraction_golden::{Step, golden, messages};

const ROOT: &str = "/storage/memories/project/memory";
const WORKSPACE: &str = "/workspace";

fn snapshot(conversation: &[Message], upto: usize) -> Snapshot<()> {
    let messages = conversation[..upto].to_vec();
    Snapshot {
        boundary: messages.last().expect("a message").id().clone(),
        messages,
        root: ROOT.to_owned(),
        working_directory: WORKSPACE.to_owned(),
        payload: (),
    }
}

#[test]
fn every_scripted_scenario_matches_nodes_scheduler() {
    let golden = golden();
    let conversation = messages(&golden.shared_conversation);
    for case in golden.scheduler_cases {
        let mut scheduler = Scheduler::<()>::new();
        let mut started: Vec<(String, usize)> = Vec::new();
        let mut running = 0;
        for (index, op) in case.ops.iter().enumerate() {
            let next = match op.op.as_str() {
                "schedule" => scheduler.schedule(snapshot(&conversation, op.upto.expect("upto"))),
                "shutdown" => {
                    scheduler.shutdown();
                    None
                }
                _ => {
                    assert_eq!(
                        op.exec,
                        Some(running - 1),
                        "{}: the running one ends",
                        case.name
                    );
                    scheduler.finished(match op.status.as_deref() {
                        Some("success") => Status::Success,
                        Some("no-op") => Status::NoOp,
                        Some("error") => Status::Error,
                        _ => Status::Aborted,
                    })
                }
            };
            if let Some(run) = next {
                started.push((run.snapshot.boundary.as_str().to_owned(), run.message_count));
                running += 1;
            }
            let step = Step {
                started: started.len(),
                cursor: scheduler.cursor().map(|id| id.as_str().to_owned()),
                has_pending_work: scheduler.has_pending_work(),
            };
            assert_eq!(step, case.steps[index], "{} after op {index}", case.name);
        }
        let expected: Vec<_> = case
            .started
            .iter()
            .map(|run| (run.boundary.clone(), run.message_count))
            .collect();
        assert_eq!(started, expected, "{}", case.name);
    }
}

#[test]
fn shutdown_cancels_the_running_execution_and_not_before() {
    let golden = golden();
    let conversation = messages(&golden.shared_conversation);
    let mut scheduler = Scheduler::<()>::new();
    let run = scheduler
        .schedule(snapshot(&conversation, 2))
        .expect("the first snapshot runs");
    assert!(!run.cancel.is_cancelled());
    scheduler.shutdown();
    assert!(run.cancel.is_cancelled());
    // The run is still the owner's until it reports back.
    assert!(scheduler.has_pending_work());
    assert!(scheduler.finished(Status::Success).is_none());
    assert!(!scheduler.has_pending_work());
    assert!(scheduler.cursor().is_none());
}

#[test]
fn a_late_report_without_a_run_changes_nothing() {
    let mut scheduler = Scheduler::<()>::new();
    assert!(scheduler.finished(Status::Success).is_none());
    assert!(scheduler.cursor().is_none());
    assert!(!scheduler.has_pending_work());
}
