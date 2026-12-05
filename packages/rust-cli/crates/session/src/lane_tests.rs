//! next 通道（docs/specs/rust-cli/query.md §5，L18）：后台通知在下一个工具边界并入当前回合，与插话按
//! 到达顺序交错；回合结束后连续的通知合成一个回合，排在 `Queue` 输入之前；提交之后才 ack。

use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::testing::{NoticeEnvironment, shell_notice, tool_use_response};
use rust_cli_kernel_api::tool::Tool;

use super::notice::{notices_in, session};
use super::*;
use crate::notices::task_notification;

fn steer(id: &str, text: &str) -> CommandEnvelope {
    CommandEnvelope {
        id: CommandId::new(id),
        command: Command::Submit {
            text: text.to_owned(),
            attachments: Vec::new(),
            delivery: Delivery::Steer,
        },
    }
}

/// 等到 actor 把这条后台工作排进通道（`BackgroundWork` 事件）。
async fn queued(events: &mut BoxStream<'static, SequencedEvent>, task: &str) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.next())
            .await
            .unwrap()
            .unwrap();
        if matches!(&event.event, KernelEvent::BackgroundWork { work, .. } if work == task) {
            return;
        }
    }
}

/// 工具边界并入的项（`queued_command`）：插话给原文，通知给任务 ID。
fn absorbed(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::Attachment(attachment) if attachment.source == "queued_command" => {
                let prompt = attachment.data["prompt"].as_str().unwrap_or_default();
                Some(match attachment.data["commandMode"].as_str() {
                    Some("task-notification") => {
                        let task = prompt.split("<task-id>").nth(1).unwrap_or_default();
                        format!("notice:{}", task.split('<').next().unwrap_or_default())
                    }
                    _ => format!("prompt:{prompt}"),
                })
            }
            _ => None,
        })
        .collect()
}

async fn asking(
    scope: &TaskScope,
    env: Arc<NoticeEnvironment>,
    replies: Vec<Vec<Result<ModelEvent, ModelError>>>,
) -> (Arc<ScriptedModel>, Session) {
    let mut script = vec![tool_use_response(
        "toolu_1",
        "AskUserQuestion",
        &serde_json::json!({"question": "which?"}),
    )];
    script.extend(replies);
    let model = Arc::new(ScriptedModel::new(script));
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(super::AskingTool)];
    let session = session(scope, env, model.clone(), tools, Vec::new()).await;
    (model, session)
}

#[tokio::test]
async fn a_notice_during_a_tool_joins_the_turn_at_the_next_tool_boundary() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let (model, session) = asking(&scope, env.clone(), vec![text_response(&["thanks"])]).await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "ask me")).await;
    let interaction = super::asked(&mut events).await;
    env.finish(shell_notice(1, "b1"));
    queued(&mut events, "b1").await;
    // 还没到工具边界：不 ack，仍算后台工作。
    assert!(env.acked().is_empty());
    session.send(super::answer("c2", interaction)).await;
    until_finished(&mut events, 1).await;
    // 通知折进工具结果之后的请求，不另开回合。
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert!(format!("{:?}", requests[1].messages).contains("<task-id>b1</task-id>"));
    let view = session.view().await.unwrap();
    assert_eq!(absorbed(&view.messages), ["notice:b1"]);
    assert!(notices_in(&view.messages).is_empty());
    assert_eq!(env.acked(), [1]);
    assert!(view.background.is_empty() && !view.running);
}

#[tokio::test]
async fn steers_and_notices_join_in_arrival_order() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let (_model, session) = asking(&scope, env.clone(), vec![text_response(&["thanks"])]).await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "ask me")).await;
    let interaction = super::asked(&mut events).await;
    env.finish(shell_notice(1, "b1"));
    queued(&mut events, "b1").await;
    session.send(steer("c2", "also b")).await;
    env.finish(shell_notice(2, "b2"));
    queued(&mut events, "b2").await;
    session.send(super::answer("c3", interaction)).await;
    until_finished(&mut events, 1).await;
    let view = session.view().await.unwrap();
    assert_eq!(
        absorbed(&view.messages),
        ["notice:b1", "prompt:also b", "notice:b2"]
    );
    assert_eq!(env.acked(), [1, 2]);
    assert!(view.queue.is_empty());
}

#[tokio::test]
async fn notices_left_at_the_end_share_one_turn_before_queued_input() {
    let gate = Arc::new(Notify::new());
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    // 第一次响应等放行（没有工具边界），之后按剧本。
    // 第一次响应等放行（回合没有工具边界），之后按剧本。
    let model = Arc::new(
        ScriptedModel::new(vec![
            text_response(&["ok"]),
            text_response(&["notices seen"]),
            text_response(&["queued seen"]),
        ])
        .gated_at(0, gate.clone()),
    );
    let session = session(&scope, env.clone(), model.clone(), Vec::new(), Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "first")).await;
    session.send(submit("c2", "queued later")).await;
    env.finish(shell_notice(1, "b1"));
    queued(&mut events, "b1").await;
    env.finish(shell_notice(2, "b2"));
    queued(&mut events, "b2").await;
    gate.notify_one();
    until_finished(&mut events, 3).await;
    // `next` 的通知先于 `later` 的排队输入；连续的通知合成一次模型请求。
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    let second = format!("{:?}", requests[1].messages);
    assert!(second.contains("b1") && second.contains("b2"), "{second}");
    assert!(!second.contains("queued later"));
    assert!(format!("{:?}", requests[2].messages.last()).contains("queued later"));
    let view = session.view().await.unwrap();
    assert_eq!(notices_in(&view.messages).len(), 2);
    assert_eq!(env.acked(), [1, 2]);
}

/// Fork (Node `turn-loop.ts`, `text_guide`): a reply without tool calls that takes a pending steer continues the turn, and
/// the same request also drains the notices waiting in the queue, after the steer. The turn finishes once; the notice
/// does not open a second turn.
#[tokio::test]
async fn a_notice_waiting_with_a_text_reply_steer_joins_the_same_request() {
    let gate = Arc::new(Notify::new());
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(
        ScriptedModel::new(vec![
            text_response(&["first reply"]),
            text_response(&["both seen"]),
        ])
        .gated_at(0, gate.clone()),
    );
    let session = session(&scope, env.clone(), model.clone(), Vec::new(), Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "first")).await;
    session.send(steer("c2", "also b")).await;
    env.finish(shell_notice(1, "b1"));
    queued(&mut events, "b1").await;
    gate.notify_one();
    until_finished(&mut events, 1).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 2, "no turn of its own for the notice");
    let second = format!("{:?}", requests[1].messages);
    assert!(second.contains("also b"), "{second}");
    assert_eq!(
        second.matches("<task-id>b1</task-id>").count(),
        1,
        "{second}"
    );
    let view = session.view().await.unwrap();
    assert_eq!(absorbed(&view.messages), ["prompt:also b", "notice:b1"]);
    assert!(notices_in(&view.messages).is_empty());
    assert_eq!(env.acked(), [1]);
    assert!(view.queue.is_empty() && view.background.is_empty() && !view.running);
}

/// Fork: with the Node desktop drain, the notices that open a turn are one meta user message with a
/// text block per notification (Node `persistBackgroundTaskNotificationBatch`); a notification
/// delivered again is found in that message and only acked.
#[tokio::test]
async fn a_desktop_notice_batch_is_one_message_with_a_block_per_notice() {
    let gate = Arc::new(Notify::new());
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(
        ScriptedModel::new(vec![
            text_response(&["ok"]),
            text_response(&["notices seen"]),
        ])
        .gated_at(0, gate.clone()),
    );
    let session = super::notice::session_with_drain(
        &scope,
        rust_cli_kernel_api::testing::registry(rust_cli_kernel_api::testing::machine(env.clone())),
        model.clone(),
        Vec::new(),
        Vec::new(),
        Arc::new(rust_cli_kernel_api::testing::FixedClock(0)),
        true,
    )
    .await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "first")).await;
    env.finish(shell_notice(1, "b1"));
    queued(&mut events, "b1").await;
    env.finish(shell_notice(2, "b2"));
    queued(&mut events, "b2").await;
    gate.notify_one();
    until_finished(&mut events, 2).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let second = format!("{:?}", requests[1].messages);
    assert!(second.contains("b1") && second.contains("b2"), "{second}");
    let view = session.view().await.unwrap();
    let batch: Vec<&UserMessage> = view
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) if matches!(&user.origin, UserOrigin::Meta { .. }) => Some(user),
            _ => None,
        })
        .collect();
    assert_eq!(batch.len(), 1);
    assert_eq!(
        batch[0].content,
        vec![
            ContentBlock::Text {
                text: task_notification(&shell_notice(1, "b1")),
            },
            ContentBlock::Text {
                text: task_notification(&shell_notice(2, "b2")),
            },
        ]
    );
    assert_eq!(env.acked(), [1, 2]);
    // Delivered again: found in the batch message, acked, no new turn.
    env.finish(shell_notice(2, "b2"));
    tokio::time::timeout(Duration::from_secs(5), async {
        while env.acked().len() < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn a_notice_already_absorbed_is_only_acked_when_it_comes_again() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let text = task_notification(&shell_notice(1, "b1"));
    let delivered = Message::Attachment(rust_cli_kernel_api::message::AttachmentMessage {
        id: rust_cli_kernel_api::ids::MessageId::new("msg_absorbed"),
        source: "queued_command".to_owned(),
        text: text.clone(),
        data: serde_json::json!({"prompt": text, "commandMode": "task-notification"}),
    });
    let model = Arc::new(ScriptedModel::new(Vec::new()));
    let session = session(
        &scope,
        env.clone(),
        model.clone(),
        Vec::new(),
        vec![delivered],
    )
    .await;
    env.finish(shell_notice(1, "b1"));
    tokio::time::timeout(Duration::from_secs(5), async {
        while env.acked().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(model.requests().is_empty());
    assert!(!session.view().await.unwrap().messages.iter().any(|message| {
        matches!(message, Message::User(user) if matches!(user.origin, UserOrigin::Meta { .. }))
    }));
}

/// Fork: the foreground promotion lease (`Command::ReserveForeground`, Node `acquireForegroundPromotionLease`): the
/// turn end while it is held starts no waiting background notice, so a send-now input submitted to the idle session
/// starts first; releasing the lease lets the notice turn follow.
#[tokio::test]
async fn a_reserved_foreground_keeps_a_waiting_notice_behind_the_promoted_input() {
    let gate = Arc::new(Notify::new());
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(
        ScriptedModel::new(vec![
            text_response(&["ok"]),
            text_response(&["promoted seen"]),
            text_response(&["notice seen"]),
        ])
        .gated_at(0, gate.clone()),
    );
    let session = session(&scope, env.clone(), model.clone(), Vec::new(), Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "first")).await;
    env.finish(shell_notice(1, "b1"));
    queued(&mut events, "b1").await;
    let reserve = |id: &str, reserved: bool| CommandEnvelope {
        id: CommandId::new(id),
        command: Command::ReserveForeground {
            reserved,
            lease: "p1".to_owned(),
        },
    };
    assert!(matches!(
        session.send(reserve("c2", true)).await,
        Ack::Accepted { .. }
    ));
    gate.notify_one();
    until_finished(&mut events, 1).await;
    // The turn end started nothing: the notice still waits and the session is idle.
    assert_eq!(model.requests().len(), 1);
    assert!(!session.view().await.unwrap().running);
    session.send(submit("c3", "promoted")).await;
    until_finished(&mut events, 1).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let second = format!("{:?}", requests[1].messages);
    assert!(
        second.contains("promoted") && !second.contains("b1"),
        "{second}"
    );
    assert!(matches!(
        session.send(reserve("c4", false)).await,
        Ack::Accepted { .. }
    ));
    until_finished(&mut events, 1).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert!(format!("{:?}", requests[2].messages).contains("b1"));
    assert_eq!(env.acked(), [1]);
}

fn lease(id: &str, reserved: bool) -> CommandEnvelope {
    owned_lease(id, "r1", reserved)
}

fn owned_lease(id: &str, owner: &str, reserved: bool) -> CommandEnvelope {
    CommandEnvelope {
        id: CommandId::new(id),
        command: Command::ReserveRelease {
            reserved,
            lease: owner.to_owned(),
        },
    }
}

fn foreground(id: &str, owner: &str, reserved: bool) -> CommandEnvelope {
    CommandEnvelope {
        id: CommandId::new(id),
        command: Command::ReserveForeground {
            reserved,
            lease: owner.to_owned(),
        },
    }
}

/// Fork: the foreground promotion lease has one owner (Node `acquireForegroundPromotionLease` answers `conflict` to
/// another lease, and `releaseForegroundPromotionLease` ends only its own): a second `sendQueuedNow` is refused, and
/// the first promotion's release cannot end a lease another promotion would still need.
#[tokio::test]
async fn the_foreground_lease_has_one_owner() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(ScriptedModel::new(Vec::new()));
    let session = session(&scope, env, model, Vec::new(), Vec::new()).await;
    assert!(matches!(
        session.send(foreground("c1", "a", true)).await,
        Ack::Accepted { .. }
    ));
    assert_eq!(
        session.send(foreground("c2", "b", true)).await,
        refused(rust_cli_kernel_api::session_api::FOREGROUND_BUSY)
    );
    assert!(matches!(
        session.send(foreground("c3", "a", true)).await,
        Ack::Accepted { .. }
    ));
    // Another lease's release changes nothing: the foreground is still held, so the release lease is refused.
    assert!(matches!(
        session.send(foreground("c4", "b", false)).await,
        Ack::Accepted { .. }
    ));
    assert_eq!(
        session.send(lease("c5", true)).await,
        refused(rust_cli_kernel_api::session_api::SESSION_BUSY)
    );
    assert!(matches!(
        session.send(foreground("c6", "a", false)).await,
        Ack::Accepted { .. }
    ));
    assert!(matches!(
        session.send(foreground("c7", "b", true)).await,
        Ack::Accepted { .. }
    ));
}

fn submit_as(id: &str, text: &str, lease: Option<&str>) -> CommandEnvelope {
    CommandEnvelope {
        id: CommandId::new(id),
        command: Command::SubmitWith {
            intent: None,
            kind: rust_cli_kernel_api::session_api::QueuedKind::Text,
            text: text.to_owned(),
            content: Vec::new(),
            delivery: Delivery::Queue,
            execution: None,
            behind_held: false,
            lease: lease.map(str::to_owned),
        },
    }
}

/// Fork: while a promotion owns the foreground, Node's admission sees `hasActiveOrQueuedTurnWork` and queues any other
/// input; only the promoted input starts. A submit that does not name the owner is queued even though the session is
/// idle (a start-now `sendText` that read an idle projection must not start ahead of the promotion), and it drains
/// after the promoted turn once the owner releases the lease.
#[tokio::test]
async fn only_the_owners_submit_starts_while_the_foreground_is_held() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(ScriptedModel::new(vec![
        text_response(&["promoted seen"]),
        text_response(&["intruder seen"]),
    ]));
    let session = session(&scope, env, model.clone(), Vec::new(), Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    assert!(matches!(
        session.send(foreground("c1", "a", true)).await,
        Ack::Accepted { .. }
    ));
    assert_eq!(
        session.send(submit_as("c2", "intruder", None)).await,
        Ack::Accepted {
            result: rust_cli_kernel_api::session_api::CommandResult::Queued
        }
    );
    let view = session.view().await.unwrap();
    assert!(!view.running);
    assert_eq!(view.queue.len(), 1);
    assert!(model.requests().is_empty());
    assert_eq!(
        session.send(submit_as("c3", "promoted", Some("a"))).await,
        Ack::Accepted {
            result: rust_cli_kernel_api::session_api::CommandResult::Done
        }
    );
    until_finished(&mut events, 1).await;
    session.send(foreground("c4", "a", false)).await;
    until_finished(&mut events, 1).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let first = format!("{:?}", requests[0].messages);
    assert!(first.contains("promoted") && !first.contains("intruder"));
    assert!(format!("{:?}", requests[1].messages).contains("intruder"));
}

fn refused(reason: &str) -> Ack {
    Ack::Rejected {
        reason: reason.to_owned(),
    }
}

/// Fork: the release lease (`Command::ReserveRelease`, `session/releaseUnderDirectory`, spec A3) is answered from
/// the actor's own state: a running turn, a queued input and a pending interaction refuse it.
#[tokio::test]
async fn the_release_lease_is_refused_while_the_session_has_work() {
    let gate = Arc::new(Notify::new());
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(
        ScriptedModel::new(vec![text_response(&["ok"]), text_response(&["next"])])
            .gated_at(0, gate.clone()),
    );
    let session = session(&scope, env, model, Vec::new(), Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "first")).await;
    // The turn runs.
    assert_eq!(
        session.send(lease("c2", true)).await,
        refused(rust_cli_kernel_api::session_api::SESSION_BUSY)
    );
    // Held queue: the turn end leaves an input queued, the session is idle.
    session
        .send(CommandEnvelope {
            id: CommandId::new("c3"),
            command: Command::HoldQueue { held: true },
        })
        .await;
    session.send(submit("c4", "waits")).await;
    gate.notify_one();
    until_finished(&mut events, 1).await;
    assert!(!session.view().await.unwrap().running);
    assert_eq!(
        session.send(lease("c5", true)).await,
        refused(rust_cli_kernel_api::session_api::SESSION_BUSY),
        "a queued input is busy"
    );
    let scope = TaskScope::root("test", |_| {});
    let (_store, _model, asking) = asking_session(&scope).await;
    let mut events = asking.subscribe(Some(0));
    asking.send(submit("a1", "ask me")).await;
    asked(&mut events).await;
    assert_eq!(
        asking.send(lease("a2", true)).await,
        refused(rust_cli_kernel_api::session_api::SESSION_BUSY),
        "a pending interaction is busy"
    );
}

/// While the lease is held the actor refuses every other command and starts no turn on its own; returning it lets a
/// waiting notice start, as a turn end would, and commands are taken again.
#[tokio::test]
async fn a_held_release_lease_refuses_commands_and_holds_the_drain() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(ScriptedModel::new(vec![
        text_response(&["notice seen"]),
        text_response(&["after"]),
    ]));
    let session = session(&scope, env.clone(), model.clone(), Vec::new(), Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    assert!(matches!(
        session.send(lease("c1", true)).await,
        Ack::Accepted { .. }
    ));
    assert_eq!(
        session.send(submit("c2", "too late")).await,
        refused(rust_cli_kernel_api::session_api::SESSION_RELEASING)
    );
    env.finish(shell_notice(1, "b1"));
    queued(&mut events, "b1").await;
    assert!(
        model.requests().is_empty(),
        "no turn starts under the lease"
    );
    assert!(matches!(
        session.send(lease("c3", false)).await,
        Ack::Accepted { .. }
    ));
    until_finished(&mut events, 1).await;
    assert!(format!("{:?}", model.requests()[0].messages).contains("b1"));
    assert!(matches!(
        session.send(submit("c4", "welcome back")).await,
        Ack::Accepted { .. }
    ));
    until_finished(&mut events, 1).await;
    assert_eq!(model.requests().len(), 2);
}

/// `sendQueuedNow` holds the foreground from its `Dequeue` to its `SubmitWith` (Node keeps the whole promotion
/// `inFlight`): a release lease taken in between would refuse the submit and lose the dequeued item.
#[tokio::test]
async fn the_release_lease_is_refused_while_a_promotion_holds_the_foreground() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(ScriptedModel::new(Vec::new()));
    let session = session(&scope, env, model, Vec::new(), Vec::new()).await;
    let foreground = |id: &str, reserved: bool| CommandEnvelope {
        id: CommandId::new(id),
        command: Command::ReserveForeground {
            reserved,
            lease: "p1".to_owned(),
        },
    };
    assert!(matches!(
        session.send(foreground("c1", true)).await,
        Ack::Accepted { .. }
    ));
    assert_eq!(
        session.send(lease("c2", true)).await,
        refused(rust_cli_kernel_api::session_api::SESSION_BUSY)
    );
    session.send(foreground("c3", false)).await;
    assert!(matches!(
        session.send(lease("c4", true)).await,
        Ack::Accepted { .. }
    ));
}

/// The lease has one owner: another release cannot take it, and its return does not end the owner's lease.
#[tokio::test]
async fn the_release_lease_has_one_owner() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let session = session(&scope, env, model, Vec::new(), Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    assert!(matches!(
        session.send(owned_lease("c1", "a", true)).await,
        Ack::Accepted { .. }
    ));
    assert_eq!(
        session.send(owned_lease("c2", "b", true)).await,
        refused(rust_cli_kernel_api::session_api::SESSION_BUSY),
        "held by another release"
    );
    assert!(
        matches!(
            session.send(owned_lease("c3", "a", true)).await,
            Ack::Accepted { .. }
        ),
        "the owner taking it again is idempotent"
    );
    assert!(matches!(
        session.send(owned_lease("c4", "b", false)).await,
        Ack::Accepted { .. }
    ));
    assert_eq!(
        session.send(submit("c5", "too early")).await,
        refused(rust_cli_kernel_api::session_api::SESSION_RELEASING),
        "another release's return leaves the owner's lease"
    );
    session.send(owned_lease("c6", "a", false)).await;
    assert!(matches!(
        session.send(submit("c7", "now")).await,
        Ack::Accepted { .. }
    ));
    until_finished(&mut events, 1).await;
}

/// A Bash stand-in (named apart: the real Bash asks for permission): it launches background command `b1`, which ends (and so does `b2`, launched earlier) before the
/// result is committed, the way a short command ends before the next request is built.
struct LaunchingTool {
    env: Arc<NoticeEnvironment>,
    gate: Arc<Notify>,
}

#[async_trait::async_trait]
impl Tool for LaunchingTool {
    fn name(&self) -> &str {
        "LaunchProbe"
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    fn description(&self, _context: &rust_cli_kernel_api::tool::PromptContext) -> String {
        String::new()
    }

    // Not read-only: like Bash it runs in call order, so its result is committed before a later tool's.
    fn is_read_only(&self, _input: &serde_json::Value) -> bool {
        false
    }

    async fn check_permissions(
        &self,
        _input: &serde_json::Value,
        _context: &rust_cli_kernel_api::tool::ToolUseContext,
    ) -> rust_cli_kernel_api::permission::PermissionDecision {
        rust_cli_kernel_api::permission::PermissionDecision::Allow {
            updated_input: None,
        }
    }

    async fn call(
        &self,
        _input: serde_json::Value,
        _context: rust_cli_kernel_api::tool::ToolUseContext,
        _progress: tokio::sync::mpsc::Sender<rust_cli_kernel_api::tool::ToolProgress>,
    ) -> Result<rust_cli_kernel_api::tool::ToolOutput, rust_cli_kernel_api::tool::ToolError> {
        self.env.finish(shell_notice(1, "b1"));
        self.env.finish(shell_notice(2, "b2"));
        self.gate.notified().await;
        Ok(rust_cli_kernel_api::tool::ToolOutput {
            content: vec![rust_cli_kernel_api::message::ToolResultContent::Text {
                text: "Command running in background with ID: b1. Output is being written to: /tmp/b1.output. You will be notified when it completes. To check interim output, use Read on that file path.".to_owned(),
            }],
            is_error: false,
            display: serde_json::Value::Null,
        })
    }
}

/// A tool that runs after the launching one in the same round and reports no launch.
struct PlainTool;

#[async_trait::async_trait]
impl Tool for PlainTool {
    fn name(&self) -> &str {
        "PlainProbe"
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    fn description(&self, _context: &rust_cli_kernel_api::tool::PromptContext) -> String {
        String::new()
    }

    fn is_read_only(&self, _input: &serde_json::Value) -> bool {
        false
    }

    async fn check_permissions(
        &self,
        _input: &serde_json::Value,
        _context: &rust_cli_kernel_api::tool::ToolUseContext,
    ) -> rust_cli_kernel_api::permission::PermissionDecision {
        rust_cli_kernel_api::permission::PermissionDecision::Allow {
            updated_input: None,
        }
    }

    async fn call(
        &self,
        _input: serde_json::Value,
        _context: rust_cli_kernel_api::tool::ToolUseContext,
        _progress: tokio::sync::mpsc::Sender<rust_cli_kernel_api::tool::ToolProgress>,
    ) -> Result<rust_cli_kernel_api::tool::ToolOutput, rust_cli_kernel_api::tool::ToolError> {
        Ok(rust_cli_kernel_api::tool::ToolOutput {
            content: vec![rust_cli_kernel_api::message::ToolResultContent::Text {
                text: "waited".to_owned(),
            }],
            is_error: false,
            display: serde_json::Value::Null,
        })
    }
}

/// One model response that calls two tools in a round (the second response's block moves to index 1).
fn two_tool_uses(first: (&str, &str), second: (&str, &str)) -> Vec<Result<ModelEvent, ModelError>> {
    let mut one = tool_use_response(first.0, first.1, &serde_json::json!({}));
    let mut two = tool_use_response(second.0, second.1, &serde_json::json!({}));
    let tail = one.split_off(one.len() - 2);
    drop(two.remove(0));
    two.truncate(two.len() - 2);
    for event in &mut two {
        if let Ok(
            ModelEvent::BlockStart { index, .. }
            | ModelEvent::BlockDelta { index, .. }
            | ModelEvent::BlockStop { index },
        ) = event
        {
            *index = 1;
        }
    }
    one.extend(two);
    one.extend(tail);
    one
}

/// Node's tracker starts when the launching tool call ends and the next request drains the queue right after the
/// round's last tool call. A command launched by that last tool is enqueued after the drain, so its completion notice is
/// not in the request that carries the launch result. A notice of another command still joins it. The held notice
/// opens its own turn when the reply ends the turn (specs/fork-rust-bash-notice-after-launch-ack.md).
#[tokio::test]
async fn a_notice_waits_for_the_request_after_its_launch_result() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let gate = Arc::new(Notify::new());
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("toolu_1", "LaunchProbe", &serde_json::json!({})),
        text_response(&["started"]),
        text_response(&["finished"]),
    ]));
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(LaunchingTool {
        env: env.clone(),
        gate: gate.clone(),
    })];
    let session = session(&scope, env.clone(), model.clone(), tools, Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "run it")).await;
    queued(&mut events, "b1").await;
    queued(&mut events, "b2").await;
    gate.notify_one();
    until_finished(&mut events, 2).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    let second = format!("{:?}", requests[1].messages);
    assert!(second.contains("<task-id>b2</task-id>"), "{second}");
    assert!(!second.contains("<task-id>b1</task-id>"), "{second}");
    let third = format!("{:?}", requests[2].messages);
    assert_eq!(third.matches("<task-id>b1</task-id>").count(), 1, "{third}");
    let view = session.view().await.unwrap();
    assert_eq!(absorbed(&view.messages), ["notice:b2"]);
    assert_eq!(env.acked().len(), 2);
    assert!(view.background.is_empty() && !view.running);
}

/// The model launches a background command and, in the same round, calls another tool. The command can end while that
/// tool runs, so Node's drain finds its notice in the queue and it joins the request after the round (the desktop E2E case
/// "background notification ... active tool-loop").
#[tokio::test]
async fn a_notice_of_a_command_launched_before_another_tool_joins_the_round() {
    let scope = TaskScope::root("test", |_| {});
    let env = Arc::new(NoticeEnvironment::default());
    let gate = Arc::new(Notify::new());
    let model = Arc::new(ScriptedModel::new(vec![
        two_tool_uses(("toolu_1", "LaunchProbe"), ("toolu_2", "PlainProbe")),
        text_response(&["finished"]),
    ]));
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(LaunchingTool {
            env: env.clone(),
            gate: gate.clone(),
        }),
        Arc::new(PlainTool),
    ];
    let session = session(&scope, env.clone(), model.clone(), tools, Vec::new()).await;
    let mut events = session.subscribe(Some(0));
    session.send(submit("c1", "run it")).await;
    queued(&mut events, "b1").await;
    queued(&mut events, "b2").await;
    gate.notify_one();
    until_finished(&mut events, 1).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let second = format!("{:?}", requests[1].messages);
    assert_eq!(
        second.matches("<task-id>b1</task-id>").count(),
        1,
        "{second}"
    );
    assert_eq!(
        second.matches("<task-id>b2</task-id>").count(),
        1,
        "{second}"
    );
    let view = session.view().await.unwrap();
    assert_eq!(absorbed(&view.messages), ["notice:b1", "notice:b2"]);
    assert_eq!(env.acked().len(), 2);
    assert!(view.background.is_empty() && !view.running);
}
