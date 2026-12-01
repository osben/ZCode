//! 嵌套后台子代理的通知（docs/specs/rust-cli/agents.md §5.1）：在跑的 owner 在工具边界收到；owner
//! 跑完但还有后台子代理时停放、收到通知后续跑；`-p` 不停放，owner 已结束时送顶层会话；前台子代理
//! 转成后台；停放的子代理可以被 TaskStop 停止。

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use rust_cli_kernel_api::agents::{AgentNotice, AgentSignal};
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::message::{ContentBlock, Message, UserOrigin};
use rust_cli_kernel_api::store::SessionStore;
use serde_json::json;

use crate::test_support::{Gates, Harness, held, text};

const ROOT: &str = "sess_parent";

/// 一个子代理：ID 与子会话。
struct Spawned {
    id: String,
    session: String,
}

/// “已启动”结果里的 agentId（测试的 ID 生成器与消息共用一个计数器，不能猜）。
fn spawned(output: &str) -> Spawned {
    let id = output
        .split("agentId: ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap()
        .to_owned();
    Spawned {
        session: format!("sess_subagent_{id}"),
        id,
    }
}

/// 主线程派生后台 P，P 里再派生后台 C；两者都在等放行。
async fn nested(harness: &Harness) -> (Spawned, Spawned) {
    let launched = harness
        .call(
            ROOT,
            "Agent",
            json!({"description": "Outer", "prompt": "Go."}),
        )
        .await;
    let outer = spawned(&text(&launched));
    harness.started(1).await;
    let launched = harness
        .call(
            &outer.session,
            "Agent",
            json!({"description": "Inner", "prompt": "Dig."}),
        )
        .await;
    let inner = spawned(&text(&launched));
    harness.started(2).await;
    (outer, inner)
}

async fn next_notice(stream: &mut BoxStream<'static, AgentSignal>) -> AgentNotice {
    loop {
        if let Some(AgentSignal::Notice(notice)) = stream.next().await {
            return notice;
        }
    }
}

fn absorbed(harness: &Harness) -> Vec<(SessionId, String)> {
    harness.absorbed.lock().unwrap().clone()
}

async fn background(harness: &Harness) -> Vec<String> {
    let signals = harness.agents.signals();
    let mut agents: Vec<String> = signals
        .background(&SessionId::new(ROOT))
        .await
        .into_iter()
        .map(|agent| agent.to_string())
        .collect();
    agents.sort();
    agents
}

fn sorted(ids: &[&String]) -> Vec<String> {
    let mut ids: Vec<String> = ids.iter().map(|id| (*id).clone()).collect();
    ids.sort();
    ids
}

async fn listed(harness: &Harness) -> String {
    text(&harness.call(ROOT, "ListAgents", json!({})).await)
}

/// 等到 P 停放（后台运行在自己的任务里推进）。
async fn parked(harness: &Harness, outer: &Spawned) {
    let row = format!("  {}  ·  general-purpose  ·  completed", outer.id);
    for _ in 0..10_000 {
        if listed(harness).await.contains(&row) {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the outer agent did not park");
}

#[tokio::test]
async fn a_running_owner_takes_the_notice_at_its_tool_boundary() {
    let gates = Gates::default();
    let harness = held(&gates, true);
    let mut root = harness.agents.signals().signals(&SessionId::new(ROOT));
    let (p, c) = nested(&harness).await;
    // 子代理里派生时按参数在后台跑；深度 2 的后台子代理仍有 Agent。
    assert!(harness.seen()[1].tools.contains(&"Agent".to_owned()));
    assert_eq!(background(&harness).await, sorted(&[&p.id, &c.id]));
    gates.release(&c.session);
    // C 的通知进了 P 的邮箱，不送顶层会话；P 放行后在工具边界取走。
    gates.release(&p.session);
    let notice = next_notice(&mut root).await;
    assert_eq!(notice.agent.as_str(), p.id);
    let taken = absorbed(&harness);
    assert_eq!(taken.len(), 1, "{taken:?}");
    assert_eq!(taken[0].0.as_str(), p.session);
    assert!(
        taken[0]
            .1
            .starts_with("<system-reminder>\n[SYSTEM NOTIFICATION")
    );
    assert!(taken[0].1.contains(&format!("<task-id>{}</task-id>", c.id)));
    assert!(
        taken[0]
            .1
            .contains("<summary>Agent \"Inner\" finished</summary>")
    );
}

#[tokio::test]
async fn an_owner_with_live_children_parks_and_resumes_on_their_notice() {
    let gates = Gates::default();
    let harness = held(&gates, true);
    let signals = harness.agents.signals();
    let mut root = signals.signals(&SessionId::new(ROOT));
    let (p, c) = nested(&harness).await;
    // P 先跑完：C 还在跑，P 停放，自己的通知推迟。
    gates.release(&p.session);
    parked(&harness, &p).await;
    assert_eq!(background(&harness).await, sorted(&[&p.id, &c.id]));
    // C 跑完：P 续跑，第一条消息是 meta 通知。
    gates.release(&c.session);
    harness.started(3).await;
    let resumed = harness.seen()[2].request.clone();
    assert_eq!(resumed.session.as_str(), p.session);
    let Some(Message::User(first)) = resumed.messages.last() else {
        panic!("expected the notice message");
    };
    assert_eq!(
        first.origin,
        UserOrigin::Meta {
            source: "task-notification".to_owned()
        }
    );
    let [ContentBlock::Text { text: prompt }] = first.content.as_slice() else {
        panic!("expected one text block");
    };
    assert!(prompt.starts_with("<system-reminder>\n[SYSTEM NOTIFICATION"));
    assert!(prompt.contains(&format!("<task-id>{}</task-id>", c.id)));
    // 续跑的消息落在 P 的子会话里。
    let stored = harness
        .store
        .load(&SessionId::new(&p.session))
        .await
        .unwrap();
    assert!(
        stored
            .messages
            .iter()
            .any(|message| *message.id() == first.id)
    );
    // 续跑结束、没有在跑的后台子代理：P 的通知送顶层会话；C 的通知只给了 P。
    gates.release(&p.session);
    let notice = next_notice(&mut root).await;
    assert_eq!(notice.agent.as_str(), p.id);
    assert!(
        notice
            .text
            .contains("<summary>Agent \"Outer\" finished</summary>")
    );
    signals.ack(&SessionId::new(ROOT), notice.seq).await;
    assert!(background(&harness).await.is_empty());
}

#[tokio::test]
async fn print_mode_does_not_park_and_late_notices_go_to_the_top_level() {
    let gates = Gates::default();
    let harness = held(&gates, false);
    let signals = harness.agents.signals();
    let mut root = signals.signals(&SessionId::new(ROOT));
    let (p, c) = nested(&harness).await;
    gates.release(&p.session);
    let outer = next_notice(&mut root).await;
    assert_eq!(outer.agent.as_str(), p.id);
    signals.ack(&SessionId::new(ROOT), outer.seq).await;
    // C 还在跑：`-p` 仍算后台工作（它的通知会送到顶层会话）。
    assert_eq!(background(&harness).await, std::slice::from_ref(&c.id));
    gates.release(&c.session);
    let inner = next_notice(&mut root).await;
    assert_eq!(inner.agent.as_str(), c.id);
    assert!(
        inner
            .text
            .contains("<summary>Agent \"Inner\" finished</summary>")
    );
    assert!(absorbed(&harness).is_empty());
}

#[tokio::test]
async fn a_foreground_owner_with_live_children_becomes_a_background_agent() {
    let gates = Gates::default();
    let harness = held(&gates, true);
    let mut root = harness.agents.signals().signals(&SessionId::new(ROOT));
    let foreground = harness.call(
        ROOT,
        "Agent",
        json!({"description": "Outer", "prompt": "Go.", "run_in_background": false}),
    );
    let drive = async {
        let first = harness.started(1).await;
        let outer = first[0].request.session.to_string();
        let launched = harness
            .call(
                &outer,
                "Agent",
                json!({"description": "Inner", "prompt": "Dig."}),
            )
            .await;
        let inner = spawned(&text(&launched));
        harness.started(2).await;
        gates.release(&outer);
        inner
    };
    let (output, c) = tokio::join!(foreground, drive);
    // 前台调用回“已启动”（`async_launched`），P 转成后台并停放。
    assert!(text(&output).starts_with("Async agent launched successfully."));
    let p = spawned(&text(&output));
    assert!(
        listed(&harness)
            .await
            .contains(&format!("  {}  ·  general-purpose  ·  completed", p.id))
    );
    gates.release(&c.session);
    harness.started(3).await;
    gates.release(&p.session);
    let notice = next_notice(&mut root).await;
    assert_eq!(notice.agent.as_str(), p.id);
}

#[tokio::test]
async fn task_stop_ends_a_parked_agent_with_its_last_report() {
    let gates = Gates::default();
    let harness = held(&gates, true);
    let mut root = harness.agents.signals().signals(&SessionId::new(ROOT));
    let (p, c) = nested(&harness).await;
    gates.release(&p.session);
    parked(&harness, &p).await;
    let stopped = harness
        .call(ROOT, "TaskStop", json!({"task_id": p.id}))
        .await;
    assert!(!stopped.is_error);
    assert!(text(&stopped).contains("\"task_type\":\"local_agent\""));
    // 摘要是 `was stopped by user`，带最后的报告与用量。
    let notice = next_notice(&mut root).await;
    assert_eq!(
        (notice.agent.as_str(), notice.status.as_str()),
        (p.id.as_str(), "killed")
    );
    assert!(
        notice
            .text
            .contains("<summary>Agent \"Outer\" was stopped by user</summary>")
    );
    assert!(
        notice
            .text
            .contains("<result>Hello from the subagent.</result>")
    );
    assert!(notice.text.contains("<usage>"));
    // C 结束时 owner 已结束：通知送顶层会话。
    gates.release(&c.session);
    let inner = next_notice(&mut root).await;
    assert_eq!(inner.agent.as_str(), c.id);
}

/// L18（结束时还有排着的消息）：SendMessage 排进来、
/// 运行结束前没取走的消息：照常结束并送出通知，再用第一条消息在后台续跑（人类来源的 user 消息）。
#[tokio::test]
async fn a_message_left_in_the_mailbox_resumes_the_agent_after_it_ends() {
    let gates = Gates::default();
    let harness = held(&gates, false);
    // 消息在这次运行最后一个工具边界之后才到：假的子循环放行后直接结束。
    harness
        .no_boundary
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut root = harness.agents.signals().signals(&SessionId::new(ROOT));
    let launched = harness
        .call(
            ROOT,
            "Agent",
            json!({"description": "Worker", "prompt": "Go."}),
        )
        .await;
    let worker = spawned(&text(&launched));
    harness.started(1).await;
    let sent = harness
        .call(
            ROOT,
            "SendMessage",
            json!({"to": worker.id, "message": "Also check the logs."}),
        )
        .await;
    assert!(
        text(&sent).contains("was sent to its active turn for local agent"),
        "{}",
        text(&sent)
    );
    // 这次运行没有取走消息（假的子循环没有工具边界）。
    gates.release(&worker.session);
    let first = next_notice(&mut root).await;
    assert!(
        first
            .text
            .contains("<summary>Agent \"Worker\" finished</summary>")
    );
    harness.started(2).await;
    let resumed = harness.seen()[1].request.clone();
    assert_eq!(resumed.session.as_str(), worker.session);
    let Some(Message::User(message)) = resumed.messages.last() else {
        panic!("expected the stranded message");
    };
    assert_eq!(message.origin, UserOrigin::Human);
    assert!(
        matches!(message.content.as_slice(), [ContentBlock::Text { text }]
        if text == "The coordinator sent a message while you were working:\nAlso check the logs.\n\nAddress this before completing your current task.")
    );
    gates.release(&worker.session);
    let second = next_notice(&mut root).await;
    assert_eq!(second.agent.as_str(), worker.id);
    assert_ne!(second.seq, first.seq);
    // 续跑不属于哪次工具调用（A8）：第二次通知没有 `<tool-use-id>`。
    assert!(first.text.contains("<tool-use-id>"));
    assert!(!second.text.contains("<tool-use-id>"));
}

/// 回合结束那一行要等的后台子代理（tui-display.md §2.7，修复线 F118）：在跑的与已结束但通知还没 ack 的都算，ack 之后
/// 不算；不问执行环境。
#[tokio::test]
async fn background_agents_count_running_ones_and_unacked_notices() {
    let gates = Gates::default();
    let harness = held(&gates, false);
    let signals = harness.agents.signals();
    let mut root = signals.signals(&SessionId::new(ROOT));
    let waited = || async {
        let mut agents: Vec<String> = signals
            .background_agents(&SessionId::new(ROOT))
            .await
            .into_iter()
            .map(|agent| agent.to_string())
            .collect();
        agents.sort();
        agents
    };
    let (p, c) = nested(&harness).await;
    assert_eq!(waited().await, sorted(&[&p.id, &c.id]));
    gates.release(&p.session);
    let outer = next_notice(&mut root).await;
    // P 已结束，通知还没 ack：照样算。
    assert_eq!(waited().await, sorted(&[&p.id, &c.id]));
    signals.ack(&SessionId::new(ROOT), outer.seq).await;
    assert_eq!(waited().await, std::slice::from_ref(&c.id));
    gates.release(&c.session);
    let inner = next_notice(&mut root).await;
    signals.ack(&SessionId::new(ROOT), inner.seq).await;
    assert!(waited().await.is_empty());
}

/// Fork (slice 3 layer B): a subagent started in an off-peak run is sent on that run's ticket, and so is a subagent
/// started from inside it (the child's own request carries the execution, and a call it makes inherits it). A
/// subagent of an ordinary run carries none.
#[tokio::test]
async fn a_subagent_of_an_off_peak_turn_is_sent_on_its_ticket() {
    let gates = Gates::default();
    let harness = held(&gates, true);
    let binding = binding("exe_1", "run-model", true);
    let expected_ticket = binding.ticket.clone();
    *harness.off_peak.binding.lock().unwrap() = Some(binding);
    let launched = harness
        .call_as_in(
            ROOT,
            "Agent",
            json!({"description": "Outer", "prompt": "Go."}),
            None,
            "run_off_peak_root",
            Some("exe_1"),
        )
        .await
        .0;
    let outer = spawned(&text(&launched));
    harness.started(1).await;
    let outer_request = harness.seen()[0].request.clone();
    assert_eq!(outer_request.off_peak_execution.as_deref(), Some("exe_1"));
    assert_eq!(outer_request.selection.model, "run-model");
    assert_eq!(outer_request.off_peak_ticket, expected_ticket);
    // The outer child's loop starts an inner subagent with its own run and execution.
    let launched = harness
        .call_as_in(
            &outer.session,
            "Agent",
            json!({"description": "Inner", "prompt": "Dig."}),
            None,
            outer_request.run.as_str(),
            outer_request.off_peak_execution.as_deref(),
        )
        .await
        .0;
    let _inner = spawned(&text(&launched));
    harness.started(2).await;
    assert_eq!(
        harness.seen()[1].request.off_peak_execution.as_deref(),
        Some("exe_1"),
        "the nested subagent is sent on the ticket too"
    );
    assert_eq!(harness.seen()[1].request.selection.model, "run-model");
    assert_eq!(harness.seen()[1].request.off_peak_ticket, expected_ticket);
}

#[tokio::test]
async fn a_subagent_of_an_ordinary_run_is_not_sent_on_a_ticket() {
    let gates = Gates::default();
    let harness = held(&gates, true);
    let launched = harness
        .call(
            ROOT,
            "Agent",
            json!({"description": "Plain", "prompt": "Go."}),
        )
        .await;
    let _plain = spawned(&text(&launched));
    harness.started(1).await;
    assert_eq!(harness.seen()[0].request.off_peak_execution, None);
}

/// Fork (slice 3 layer B, Node `readWork`): the work of an off-peak run is its own background subagents, running and
/// then until their notice is committed. An agent of another run, or of no run, is not the run's work.
#[tokio::test]
async fn the_off_peak_work_of_a_run_is_its_own_agents_and_their_uncommitted_notices() {
    use rust_cli_kernel_api::agents::OffPeakAgentWork;
    let gates = Gates::default();
    let harness = held(&gates, true);
    let signals = harness.agents.signals();
    let root = SessionId::new(ROOT);
    let mut notices = signals.signals(&root);
    *harness.off_peak.binding.lock().unwrap() = Some(binding("exe_1", "run-model", true));
    let launched = harness
        .call_as_in(
            ROOT,
            "Agent",
            json!({"description": "Ours", "prompt": "Go."}),
            None,
            "run_off_peak_root",
            Some("exe_1"),
        )
        .await
        .0;
    let ours = spawned(&text(&launched));
    harness.started(1).await;
    *harness.off_peak.binding.lock().unwrap() = None;
    let launched = harness
        .call(
            ROOT,
            "Agent",
            json!({"description": "Plain", "prompt": "Go."}),
        )
        .await;
    let plain = spawned(&text(&launched));
    harness.started(2).await;
    let running = OffPeakAgentWork {
        running: true,
        notifying: false,
    };
    assert_eq!(signals.off_peak_work(&root, "exe_1").await, running);
    assert_eq!(
        signals.off_peak_work(&root, "exe_2").await,
        OffPeakAgentWork::default(),
        "another run's execution has no work here"
    );
    // The ordinary agent ends: its notice does not count for the run.
    gates.release(&plain.session);
    let _ = next_notice(&mut notices).await;
    assert_eq!(signals.off_peak_work(&root, "exe_1").await, running);
    // The run's agent ends: until its notice is committed (acked) the run still has work.
    gates.release(&ours.session);
    let notice = next_notice(&mut notices).await;
    assert_eq!(notice.agent.as_str(), ours.id);
    assert_eq!(
        signals.off_peak_work(&root, "exe_1").await,
        OffPeakAgentWork {
            running: false,
            notifying: true
        }
    );
    signals.ack(&root, notice.seq).await;
    assert_eq!(
        signals.off_peak_work(&root, "exe_1").await,
        OffPeakAgentWork::default()
    );
}

fn binding(
    execution: &str,
    model: &str,
    ticket: bool,
) -> rust_cli_kernel_api::off_peak::ChildBinding {
    let mut selection = rust_cli_kernel_api::testing::selection();
    selection.model = model.to_owned();
    rust_cli_kernel_api::off_peak::ChildBinding {
        execution: execution.to_owned(),
        selection: Some(selection),
        ticket: ticket.then(|| {
            rust_cli_kernel_api::off_peak_ticket::TicketSource(std::sync::Arc::new(NoTicket))
        }),
    }
}

struct NoTicket;

#[async_trait::async_trait]
impl rust_cli_kernel_api::off_peak_ticket::OffPeakTicketSource for NoTicket {
    async fn acquire(
        &self,
    ) -> Result<rust_cli_kernel_api::off_peak_ticket::Ticket, rust_cli_kernel_api::model::ModelError>
    {
        unreachable!("never sent in these tests")
    }

    fn refused_as_expired(
        &self,
        _provider: &str,
        _error: &rust_cli_kernel_api::model::ModelError,
    ) -> bool {
        false
    }

    async fn expired(
        &self,
        _ticket_id: &str,
    ) -> Result<(), rust_cli_kernel_api::model::ModelError> {
        Ok(())
    }
}

/// Node reads the session's current off-peak run on every start, resumes included (`runAgentToCompletion`, then
/// `runExploreAgent`). A child spawned in a normal turn and resumed inside a later run is bound to that run: its model,
/// its ticket and its place in the run's work.
#[tokio::test]
async fn a_child_resumed_inside_a_run_is_bound_to_that_run() {
    let gates = Gates::default();
    let harness = held(&gates, false);
    let signals = harness.agents.signals();
    let root = SessionId::new(ROOT);
    let mut notices = signals.signals(&root);
    let launched = harness
        .call(
            ROOT,
            "Agent",
            json!({"description": "Worker", "prompt": "Go."}),
        )
        .await;
    let worker = spawned(&text(&launched));
    harness.started(1).await;
    assert_eq!(harness.seen()[0].request.off_peak_execution, None);
    gates.release(&worker.session);
    let _ = next_notice(&mut notices).await;
    // Run B opens, and the finished child is resumed.
    *harness.off_peak.binding.lock().unwrap() = Some(binding("exe_B", "run-b-model", true));
    let _ = harness
        .call(
            ROOT,
            "SendMessage",
            json!({"to": worker.id, "message": "again"}),
        )
        .await;
    harness.started(2).await;
    let resumed = harness.seen()[1].request.clone();
    assert_eq!(resumed.off_peak_execution.as_deref(), Some("exe_B"));
    assert_eq!(resumed.selection.model, "run-b-model");
    assert!(resumed.off_peak_ticket.is_some());
    assert!(
        signals.off_peak_work(&root, "exe_B").await.running,
        "the resumed child is run B's work"
    );
}

/// A child spawned inside run A and resumed when no run is open is bound to no run: no execution, no ticket, and not run
/// A's model.
#[tokio::test]
async fn a_child_resumed_after_its_run_ended_keeps_nothing_of_it() {
    let gates = Gates::default();
    let harness = held(&gates, false);
    let signals = harness.agents.signals();
    let root = SessionId::new(ROOT);
    let mut notices = signals.signals(&root);
    *harness.off_peak.binding.lock().unwrap() = Some(binding("exe_A", "run-a-model", true));
    let launched = harness
        .call_as_in(
            ROOT,
            "Agent",
            json!({"description": "Worker", "prompt": "Go."}),
            None,
            "run_off_peak_root",
            Some("exe_A"),
        )
        .await
        .0;
    let worker = spawned(&text(&launched));
    harness.started(1).await;
    let first = harness.seen()[0].request.clone();
    assert_eq!(first.off_peak_execution.as_deref(), Some("exe_A"));
    assert_eq!(first.selection.model, "run-a-model");
    gates.release(&worker.session);
    let _ = next_notice(&mut notices).await;
    // Run A is over.
    *harness.off_peak.binding.lock().unwrap() = None;
    let _ = harness
        .call(
            ROOT,
            "SendMessage",
            json!({"to": worker.id, "message": "again"}),
        )
        .await;
    harness.started(2).await;
    let resumed = harness.seen()[1].request.clone();
    assert_eq!(resumed.off_peak_execution, None);
    assert!(resumed.off_peak_ticket.is_none());
    assert_ne!(resumed.selection.model, "run-a-model");
    assert!(!signals.off_peak_work(&root, "exe_A").await.running);
}
