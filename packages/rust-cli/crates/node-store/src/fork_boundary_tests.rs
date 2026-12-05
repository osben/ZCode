//! Fork: the stable fork boundary of a completed turn, the mid-turn notice row it spans, and the product turn id the
//! first fork adds (specs/fork-rust-notice-steer-fork-boundary.md).
use rust_cli_kernel_api::goal::{GoalPhase, GoalState};
use rust_cli_kernel_api::hooks::queued_command;
use rust_cli_kernel_api::ids::{MessageId, SessionId};
use rust_cli_kernel_api::message::{AttachmentMessage, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::metering::CallStatus;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::store::{Fact, SessionFork, SessionStore};
use serde_json::{Value, json};

use crate::tests::{TestStore, assistant, batch, selection, started, text, user};

fn sid(id: &str) -> SessionId {
    SessionId::new(id)
}

fn notice_text(task: &str) -> String {
    format!(
        "<system-reminder>\n<task-notification>\n<task-id>{task}</task-id>\n<status>completed</status>\n\
         <summary>Agent \"{task}\" finished</summary>\n</task-notification>\n</system-reminder>"
    )
}

/// The attachment the main loop commits for a notice absorbed at a tool boundary (query `commit_absorbed`).
fn absorbed_notice(id: &str, task: &str) -> Fact {
    let body = notice_text(task);
    Fact::MessageAppended {
        message: Message::Attachment(AttachmentMessage {
            id: MessageId::new(id),
            source: queued_command::SOURCE.to_owned(),
            text: body.clone(),
            data: json!({
                queued_command::PROMPT_KEY: body,
                queued_command::MODE_KEY: queued_command::TASK_NOTIFICATION,
            }),
        }),
    }
}

/// The meta user message of a notice that opened a turn on its own.
fn idle_notice(id: &str, task: &str) -> Fact {
    Fact::MessageAppended {
        message: Message::User(UserMessage {
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
            intent: None,
            id: MessageId::new(id),
            content: vec![text(&notice_text(task))],
            origin: UserOrigin::Meta {
                source: queued_command::TASK_NOTIFICATION.to_owned(),
            },
        }),
    }
}

fn typed_steer(id: &str) -> Fact {
    Fact::MessageAppended {
        message: Message::Attachment(queued_command::steer_attachment(
            MessageId::new(id),
            "go on",
            rust_cli_kernel_api::hooks::SteerSender::User,
            Some("cmd_1"),
            None,
        )),
    }
}

async fn commit(t: &TestStore, session: &str, facts: Vec<Fact>) {
    t.store
        .commit(&sid(session), batch(None, facts))
        .await
        .unwrap();
}

fn ended(status: CallStatus) -> Fact {
    Fact::TurnEnded { status }
}

fn info(t: &TestStore, id: &str) -> Value {
    let rows = t.rows(&format!("select data from message where id = '{id}'"));
    serde_json::from_str(rows[0][0].as_str().unwrap()).unwrap()
}

fn anchor(t: &TestStore, id: &str) -> Value {
    info(t, id)["anchor"].clone()
}

fn ids(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect()
}

/// A mid-turn notice is Node's background notice with the steer presentation, and the cold read gives back the
/// attachment the loop committed, so the model sees the same text before and after a restart.
#[tokio::test]
async fn an_absorbed_notice_is_stored_like_a_node_steer_notice_and_reads_back_unchanged() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    let facts = vec![
        user("msg_1_u1", "work"),
        assistant("msg_2_a1", vec![text("tool round")], None),
        absorbed_notice("msg_3_n1", "agent_1"),
        assistant("msg_4_a2", vec![text("done")], None),
    ];
    commit(&t, "sess_1", facts.clone()).await;

    let notice = info(&t, "msg_3_n1");
    assert_eq!(notice["role"], "user");
    assert_eq!(notice["source"], "background_task");
    assert_eq!(notice["metadata"]["source"], "background_task");
    assert_eq!(
        notice["metadata"]["inputPresentation"],
        "task_notification_steer"
    );
    let origin = &notice["metadata"]["originMeta"];
    assert_eq!(origin["backgroundSource"], "subagent");
    assert_eq!(origin["workId"], "agent_1");
    assert_eq!(notice["semantics"]["kind"], "background_notification");
    assert_eq!(notice["visibility"], "model-only");

    let loaded = t.store.load(&sid("sess_1")).await.unwrap();
    let attachment = loaded
        .messages
        .iter()
        .find(|message| message.id().as_str() == "msg_3_n1")
        .unwrap();
    let Fact::MessageAppended { message } = &facts[2] else {
        unreachable!()
    };
    assert_eq!(attachment, message);
}

/// A notice that opens a turn keeps the idle presentation.
#[tokio::test]
async fn an_idle_notice_keeps_the_idle_presentation() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    commit(
        &t,
        "sess_1",
        vec![
            user("msg_1_u1", "work"),
            assistant("msg_2_a1", vec![text("one")], None),
            idle_notice("msg_3_n1", "agent_1"),
            assistant("msg_4_a2", vec![text("seen")], None),
        ],
    )
    .await;
    assert_eq!(
        info(&t, "msg_3_n1")["metadata"]["inputPresentation"],
        "task_notification"
    );
}

/// Node `persistStableForkCompletionBoundary`: the final assistant of a successful turn records the turn's raw
/// message ids (the mid-turn notice among them), its own id, the rounds, and the goal at that point.
#[tokio::test]
async fn a_completed_turn_records_its_boundary_on_the_final_assistant() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    commit(
        &t,
        "sess_1",
        vec![
            user("msg_1_u1", "work"),
            assistant("msg_2_a1", vec![text("tool round")], None),
            absorbed_notice("msg_3_n1", "agent_1"),
            assistant("msg_4_a2", vec![text("done")], None),
        ],
    )
    .await;
    // The turn's earlier assistant has no boundary; the turn's end writes it.
    assert!(anchor(&t, "msg_4_a2").get("boundaryMessageId").is_none());
    commit(&t, "sess_1", vec![ended(CallStatus::Completed)]).await;

    assert!(anchor(&t, "msg_2_a1").get("orderedMessageIds").is_none());
    let boundary = anchor(&t, "msg_4_a2");
    assert_eq!(
        ids(&boundary["orderedMessageIds"]),
        ["msg_1_u1", "msg_2_a1", "msg_3_n1", "msg_4_a2"]
    );
    assert_eq!(boundary["boundaryMessageId"], "msg_4_a2");
    assert_eq!(boundary["historyRoundCount"], 2);
    assert_eq!(boundary["goalBoundary"], json!({"kind": "none"}));
    // Node adds the product turn id at the first fork, not at the turn's end.
    assert!(boundary.get("productTurnId").is_none());
}

#[tokio::test]
async fn an_interrupted_or_failed_turn_has_no_boundary() {
    for status in [CallStatus::Cancelled, CallStatus::Error] {
        let t = TestStore::new();
        started(&t, "sess_1").await;
        t.source.at(2000);
        commit(
            &t,
            "sess_1",
            vec![
                user("msg_1_u1", "work"),
                assistant("msg_2_a1", vec![text("partial")], None),
                ended(status),
            ],
        )
        .await;
        assert!(anchor(&t, "msg_2_a1").get("boundaryMessageId").is_none());
    }
}

/// A notice that opened its turn is the turn's start, not the human input before it.
#[tokio::test]
async fn a_notice_opened_turn_starts_at_its_notice() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    commit(
        &t,
        "sess_1",
        vec![
            user("msg_1_u1", "work"),
            assistant("msg_2_a1", vec![text("one")], None),
            ended(CallStatus::Completed),
            idle_notice("msg_3_n1", "agent_1"),
            idle_notice("msg_4_n2", "agent_2"),
            assistant("msg_5_a2", vec![text("two")], None),
            ended(CallStatus::Completed),
        ],
    )
    .await;
    let first = anchor(&t, "msg_2_a1");
    assert_eq!(ids(&first["orderedMessageIds"]), ["msg_1_u1", "msg_2_a1"]);
    let second = anchor(&t, "msg_5_a2");
    assert_eq!(
        ids(&second["orderedMessageIds"]),
        ["msg_3_n1", "msg_4_n2", "msg_5_a2"]
    );
    assert_eq!(second["historyRoundCount"], 1);
}

/// Node moves the segment start to the latest drained guide (`turn-guide-drain.ts`); a notice does not move it.
#[tokio::test]
async fn a_typed_steer_moves_the_segment_start_but_a_notice_does_not() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    commit(
        &t,
        "sess_1",
        vec![
            user("msg_1_u1", "work"),
            assistant("msg_2_a1", vec![text("round")], None),
            typed_steer("msg_3_s1"),
            absorbed_notice("msg_4_n1", "agent_1"),
            assistant("msg_5_a2", vec![text("done")], None),
            ended(CallStatus::Completed),
        ],
    )
    .await;
    let boundary = anchor(&t, "msg_5_a2");
    assert_eq!(
        ids(&boundary["orderedMessageIds"]),
        ["msg_3_s1", "msg_4_n1", "msg_5_a2"]
    );
    assert_eq!(boundary["historyRoundCount"], 2);
}

#[tokio::test]
async fn a_goal_is_snapshotted_without_its_active_run() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    commit(
        &t,
        "sess_1",
        vec![
            user("msg_1_u1", "work"),
            Fact::GoalTargetSaved {
                goal: GoalState {
                    target: "goal_1".to_owned(),
                    objective: "tests pass".to_owned(),
                    status: GoalPhase::Active,
                    iteration: 0,
                    time_used_seconds: 30,
                    active_run_started_at_ms: Some(1500),
                    summary_title: Some("Green".to_owned()),
                    verifications: Vec::new(),
                },
                seen_at_ms: 1800,
            },
            assistant("msg_2_a1", vec![text("done")], None),
            ended(CallStatus::Completed),
        ],
    )
    .await;
    let goal = anchor(&t, "msg_2_a1")["goalBoundary"].clone();
    assert_eq!(goal["kind"], "snapshot");
    assert_eq!(goal["target"]["sessionID"], "sess_1");
    assert_eq!(goal["target"]["targetID"], "goal_1");
    assert_eq!(goal["target"]["objective"], "tests pass");
    assert_eq!(goal["target"]["summaryTitle"], "Green");
    assert_eq!(goal["target"]["activeInputId"], Value::Null);
    assert_eq!(goal["target"]["activeRunStartedAtMs"], Value::Null);
    assert_eq!(goal["target"]["activeRunLastSeenAtMs"], Value::Null);
    assert_eq!(goal["verificationEntryIds"], json!([]));
}

fn fork(parent: &str, child: &str, through: &str) -> SessionFork {
    SessionFork {
        parent: sid(parent),
        child: sid(child),
        created_at_ms: 36_000,
        through: Some(MessageId::new(through)),
        kind: Default::default(),
        selection: selection(),
        mode: PermissionMode::AcceptEdits,
        plan: false,
        execution: None,
    }
}

fn rows_of(t: &TestStore, session: &str) -> Vec<Vec<Value>> {
    t.rows(&format!(
        "select id, data from message where session_id = '{session}' order by sequence"
    ))
}

/// Node `persistResolvedAnchor` and `createForkIdentityMap`: the first fork adds the product turn id (the message that
/// opened the turn) to the parent's boundary; the child's anchor names the child's copy of it; later forks leave the
/// parent's rows as they are.
#[tokio::test]
async fn the_first_fork_adds_the_product_turn_id_and_later_forks_leave_the_parent_alone() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    commit(
        &t,
        "sess_1",
        vec![
            user("msg_1_u1", "work"),
            assistant("msg_2_a1", vec![text("round")], None),
            absorbed_notice("msg_3_n1", "agent_1"),
            assistant("msg_4_a2", vec![text("done")], None),
            ended(CallStatus::Completed),
        ],
    )
    .await;
    assert!(anchor(&t, "msg_4_a2").get("productTurnId").is_none());

    t.store
        .fork(fork("sess_1", "sess_2", "msg_4_a2"))
        .await
        .unwrap();
    let parent = anchor(&t, "msg_4_a2");
    assert_eq!(parent["productTurnId"], "msg_1_u1");
    assert_ne!(parent["productTurnId"], "msg_3_n1");
    let stable = rows_of(&t, "sess_1");

    let child_ids: Vec<String> = rows_of(&t, "sess_2")
        .iter()
        .map(|row| row[0].as_str().unwrap().to_owned())
        .collect();
    let copied = t.rows(
        "select id, data from message where session_id = 'sess_2' and data like '%boundaryMessageId%'",
    );
    assert_eq!(copied.len(), 1);
    let child: Value = serde_json::from_str(copied[0][1].as_str().unwrap()).unwrap();
    let child = &child["anchor"];
    assert!(child_ids.contains(&child["productTurnId"].as_str().unwrap().to_owned()));
    assert_eq!(child["boundaryMessageId"], copied[0][0]);
    assert!(
        ids(&child["orderedMessageIds"])
            .iter()
            .all(|id| child_ids.iter().any(|known| known == id))
    );
    // The notice is inside the child's segment, and the product turn is not the notice.
    assert_eq!(ids(&child["orderedMessageIds"]).len(), 4);
    assert_ne!(child["productTurnId"], child["orderedMessageIds"][2]);

    // A fork of the fork, and a second fork of the parent, write no parent row.
    t.store
        .fork(fork("sess_1", "sess_3", "msg_4_a2"))
        .await
        .unwrap();
    assert_eq!(rows_of(&t, "sess_1"), stable);
}

/// Node `finishTargetRun` settles the running stretch before `persistStableForkCompletionBoundary` snapshots the goal,
/// so the snapshot's `timeUsedSeconds` already holds the stretch up to the completion.
#[tokio::test]
async fn the_goal_snapshot_settles_the_running_stretch_at_completion() {
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    commit(
        &t,
        "sess_1",
        vec![
            user("msg_1_u1", "work"),
            Fact::GoalTargetSaved {
                goal: GoalState {
                    target: "goal_1".to_owned(),
                    objective: "tests pass".to_owned(),
                    status: GoalPhase::Active,
                    iteration: 0,
                    time_used_seconds: 30,
                    active_run_started_at_ms: Some(2000),
                    summary_title: None,
                    verifications: Vec::new(),
                },
                seen_at_ms: 2000,
            },
            assistant("msg_2_a1", vec![text("done")], None),
        ],
    )
    .await;
    t.source.at(12_500);
    commit(&t, "sess_1", vec![ended(CallStatus::Completed)]).await;
    let goal = anchor(&t, "msg_2_a1")["goalBoundary"].clone();
    assert_eq!(goal["target"]["timeUsedSeconds"], 40);
    assert_eq!(goal["target"]["activeRunStartedAtMs"], Value::Null);
}

/// After a rewind the messages past the cursor stay in the table but are not part of the conversation: neither the
/// segment nor the verifier entries of the boundary may name them (Node forks the active branch only).
#[tokio::test]
async fn a_boundary_after_a_rewind_names_only_active_branch_messages() {
    use rust_cli_kernel_api::goal::{GoalVerification, VerificationStatus, VerificationVerdict};
    use rust_cli_kernel_api::store::RevertCursor;
    let t = TestStore::new();
    started(&t, "sess_1").await;
    t.source.at(2000);
    let goal = Fact::GoalTargetSaved {
        goal: GoalState {
            target: "goal_1".to_owned(),
            objective: "tests pass".to_owned(),
            status: GoalPhase::Active,
            iteration: 0,
            time_used_seconds: 0,
            active_run_started_at_ms: None,
            summary_title: None,
            verifications: Vec::new(),
        },
        seen_at_ms: 2000,
    };
    let verify = |id: &str, anchor: &str| Fact::GoalVerificationRecorded {
        verification: GoalVerification {
            target_id: "goal_1".to_owned(),
            status: VerificationStatus::Completed,
            verification_id: id.to_owned(),
            verification: Some(VerificationVerdict {
                passed: false,
                reason: "no".to_owned(),
                next_action: None,
            }),
            goal_iteration: 1,
            anchor_assistant_message_id: Some(anchor.to_owned()),
            anchor_turn_id: None,
        },
        at_ms: 2000,
    };
    commit(
        &t,
        "sess_1",
        vec![
            user("msg_1_u1", "one"),
            goal,
            assistant("msg_2_a1", vec![text("one")], None),
            verify("ver_1", "msg_2_a1"),
            ended(CallStatus::Completed),
            user("msg_3_u2", "two"),
            assistant("msg_4_a2", vec![text("two")], None),
            verify("ver_2", "msg_4_a2"),
            ended(CallStatus::Completed),
            Fact::RevertSet {
                cursor: RevertCursor {
                    target: MessageId::new("msg_3_u2"),
                    kept: vec![MessageId::new("msg_1_u1"), MessageId::new("msg_2_a1")],
                    cut_after: MessageId::new("msg_4_a2"),
                    generation: 1,
                },
            },
            user("msg_5_u3", "three"),
            assistant("msg_6_a3", vec![text("three")], None),
            ended(CallStatus::Completed),
        ],
    )
    .await;
    let boundary = anchor(&t, "msg_6_a3");
    assert_eq!(
        ids(&boundary["orderedMessageIds"]),
        ["msg_5_u3", "msg_6_a3"]
    );
    let entries = ids(&boundary["goalBoundary"]["verificationEntryIds"]);
    assert_eq!(entries.len(), 1, "{entries:?}");
}
