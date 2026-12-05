//! 子代理的信号：后台子代理的通知空闲时开新回合、提交后才 ack、重复送达只 ack；任务清单变化变成
//! `TasksChanged`；后台子代理算在 `view.background` 里（docs/specs/rust-cli/agents.md §5）。

use std::sync::Mutex;

use async_trait::async_trait;
use rust_cli_kernel_api::agents::{AgentNotice, AgentSignal, AgentSignals};
use rust_cli_kernel_api::ids::{AgentId, ShellTaskId};
use rust_cli_kernel_api::message::{ContentBlock, Message, UserOrigin};
use serde_json::json;
use tokio::sync::mpsc;

use super::*;

/// 信号由测试推送；记下 ack；后台子代理列表由测试设定。
struct FakeSignals {
    receiver: Mutex<Option<mpsc::UnboundedReceiver<AgentSignal>>>,
    acked: Mutex<Vec<u64>>,
    background: Mutex<Vec<AgentId>>,
}

#[async_trait]
impl AgentSignals for FakeSignals {
    fn signals(&self, _session: &SessionId) -> BoxStream<'static, AgentSignal> {
        let receiver = self.receiver.lock().unwrap().take().unwrap();
        stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|signal| (signal, receiver))
        })
        .boxed()
    }

    async fn ack(&self, _session: &SessionId, seq: u64) {
        self.acked.lock().unwrap().push(seq);
        self.background.lock().unwrap().clear();
    }

    async fn background(&self, _session: &SessionId) -> Vec<AgentId> {
        self.background.lock().unwrap().clone()
    }
}

fn notice(seq: u64) -> AgentSignal {
    AgentSignal::Notice(AgentNotice {
        seq,
        agent: AgentId::new("agent_1"),
        status: rust_cli_kernel_api::env_shell::BackgroundStatus::Completed,
        text: "<system-reminder>\nagent done\n</system-reminder>".to_owned(),
        off_peak_execution: None,
    })
}

#[tokio::test]
async fn an_agent_notice_starts_a_turn_and_is_acked_after_the_commit() {
    let scope = TaskScope::root("test", |_| {});
    let (sender, receiver) = mpsc::unbounded_channel();
    let signals = Arc::new(FakeSignals {
        receiver: Mutex::new(Some(receiver)),
        acked: Mutex::default(),
        background: Mutex::new(vec![AgentId::new("agent_1")]),
    });
    let store = Arc::new(MemoryStore::default());
    store.create(meta()).await.unwrap();
    let ids = Arc::new(SequentialIds::default());
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["noted"])]));
    let env = Arc::new(UnusedEnvironment);
    let runner = Arc::new(QueryLoop::new(QueryParts {
        compositions: Default::default(),
        tool_search_modes: None,
        project_memory: None,
        model,
        context: Arc::new(FixedContext(Vec::new())),
        tools: Arc::new(NoTools),
        executor: Arc::new(FailingExecutor),
        compactor: Arc::new(NeverCompact),
        hooks: Arc::new(NoHooks),
        ids: ids.clone(),
        clock: Arc::new(rust_cli_kernel_api::testing::FixedClock(0)),
        machines: rust_cli_kernel_api::testing::environments(env.clone()),
        artifacts: store.clone(),
        operations: rust_cli_kernel_api::env::Operations::new(Generation::new("g1"), ids.clone()),
        non_interactive: false,
        limits: rust_cli_query::RequestLimits::default(),
    }));
    let env = Arc::new(UnusedEnvironment);
    let session = Session::spawn(
        SessionDeps {
            compositions: Default::default(),
            agents: signals.clone(),
            cron: Arc::new(rust_cli_kernel_api::cron::NoCron),
            store,
            ids: ids.clone(),
            runner,
            compactor: Arc::new(rust_cli_kernel_api::testing::NeverCompact),
            machines: rust_cli_kernel_api::testing::environments(env.clone()),
            max_turns: None,
            hooks: Arc::new(rust_cli_kernel_api::testing::NoHooks),
            commands: Arc::new(rust_cli_kernel_api::user_command::NoUserCommands),
            inputs: Arc::new(rust_cli_kernel_api::user_input::NoUserInputs),
            artifacts: Arc::new(rust_cli_kernel_api::testing::MemoryArtifacts::default()),
            clock: Arc::new(rust_cli_kernel_api::testing::FixedClock(0)),
            operations: rust_cli_kernel_api::env::Operations::new(
                rust_cli_kernel_api::ids::Generation::new("g1"),
                ids.clone(),
            ),
            spawner: scope.spawner(),
            closing: scope.spawner(),
            titles: None,
            side_model: Arc::new(rust_cli_kernel_api::testing::ScriptedModel::new(Vec::new())),
            released: Arc::new(crate::NothingToRelease),
            directory_rules: Arc::new(rust_cli_kernel_api::orchestration::NoDirectoryRules),
            peers: crate::PeerDeps::off(),
            detached: None,
            one_input_per_turn: false,
            off_peak: None,
            desktop_goals: false,
            fork_while_running: false,
            error_holds_queue: false,
            session_start_extras: true,
            typed_compact: false,
            hook_rows: false,
            memory_agents: None,
        },
        SessionState {
            preserved_usage: Vec::new(),
            commands: Default::default(),
            meta: meta(),
            messages: Vec::new(),
            earlier: Vec::new(),
            selection: selection(),
            mode: PermissionMode::Default.into(),
            checkpoints: Vec::new(),
            start: rust_cli_kernel_api::session_api::StartSource::Startup,
            start_held: false,
            execution_worktree: None,
            turn: None,
            last_turn_failed: false,
            child_live: None,
            title_pending: true,
            title_source: None,
            permission_grant: None,
            goal_target: None,
            goal_verifications: Vec::new(),
            message_models: Default::default(),
            tool_displays: Default::default(),
            marks: Default::default(),
        },
        Opened::Loaded,
    );
    let view = session.view().await.unwrap();
    assert_eq!(view.background, [ShellTaskId::new("agent_1")]);
    let mut events = session.subscribe(Some(0));
    sender
        .send(AgentSignal::TasksChanged {
            tasks: json!([{"id": "1"}]),
        })
        .unwrap();
    sender.send(notice(1)).unwrap();
    let seen = until_finished(&mut events, 1).await;
    assert!(seen.iter().any(
        |event| matches!(event, KernelEvent::TasksChanged { tasks } if tasks[0]["id"] == "1")
    ));
    assert!(seen.iter().any(|event| matches!(
        event,
        KernelEvent::BackgroundWork { work, status } if work == "agent_1" && *status == rust_cli_kernel_api::env_shell::BackgroundStatus::Completed
    )));
    assert_eq!(*signals.acked.lock().unwrap(), [1]);
    // 重复送达：对话里已有同文本的 meta 消息，只 ack，不开回合。
    sender.send(notice(1)).unwrap();
    let view = loop {
        let view = session.view().await.unwrap();
        if signals.acked.lock().unwrap().len() == 2 {
            break view;
        }
        tokio::task::yield_now().await;
    };
    let notices: Vec<&Message> = view
        .messages
        .iter()
        .filter(|message| matches!(message, Message::User(user) if user.origin == UserOrigin::Meta { source: "task-notification".to_owned() }))
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(
        matches!(notices[0], Message::User(user) if matches!(user.content.as_slice(), [ContentBlock::Text { text }] if text.contains("agent done")))
    );
    assert!(view.background.is_empty());
}

/// Opens a session whose agent signals are `signals` (the setup of the notice test above).
async fn open_with(signals: Arc<FakeSignals>, scope: &TaskScope) -> Session {
    let store = Arc::new(MemoryStore::default());
    store.create(meta()).await.unwrap();
    let ids = Arc::new(SequentialIds::default());
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["noted"])]));
    let env = Arc::new(UnusedEnvironment);
    let runner = Arc::new(QueryLoop::new(QueryParts {
        compositions: Default::default(),
        tool_search_modes: None,
        project_memory: None,
        model,
        context: Arc::new(FixedContext(Vec::new())),
        tools: Arc::new(NoTools),
        executor: Arc::new(FailingExecutor),
        compactor: Arc::new(NeverCompact),
        hooks: Arc::new(NoHooks),
        ids: ids.clone(),
        clock: Arc::new(rust_cli_kernel_api::testing::FixedClock(0)),
        machines: rust_cli_kernel_api::testing::environments(env.clone()),
        artifacts: store.clone(),
        operations: rust_cli_kernel_api::env::Operations::new(Generation::new("g1"), ids.clone()),
        non_interactive: false,
        limits: rust_cli_query::RequestLimits::default(),
    }));
    Session::spawn(
        SessionDeps {
            compositions: Default::default(),
            agents: signals,
            cron: Arc::new(rust_cli_kernel_api::cron::NoCron),
            store,
            ids: ids.clone(),
            runner,
            compactor: Arc::new(rust_cli_kernel_api::testing::NeverCompact),
            machines: rust_cli_kernel_api::testing::environments(env),
            max_turns: None,
            hooks: Arc::new(rust_cli_kernel_api::testing::NoHooks),
            commands: Arc::new(rust_cli_kernel_api::user_command::NoUserCommands),
            inputs: Arc::new(rust_cli_kernel_api::user_input::NoUserInputs),
            artifacts: Arc::new(rust_cli_kernel_api::testing::MemoryArtifacts::default()),
            clock: Arc::new(rust_cli_kernel_api::testing::FixedClock(0)),
            operations: rust_cli_kernel_api::env::Operations::new(
                rust_cli_kernel_api::ids::Generation::new("g1"),
                ids,
            ),
            spawner: scope.spawner(),
            closing: scope.spawner(),
            titles: None,
            side_model: Arc::new(rust_cli_kernel_api::testing::ScriptedModel::new(Vec::new())),
            released: Arc::new(crate::NothingToRelease),
            directory_rules: Arc::new(rust_cli_kernel_api::orchestration::NoDirectoryRules),
            peers: crate::PeerDeps::off(),
            detached: None,
            one_input_per_turn: false,
            off_peak: None,
            desktop_goals: false,
            fork_while_running: false,
            error_holds_queue: false,
            session_start_extras: true,
            typed_compact: false,
            hook_rows: false,
            memory_agents: None,
        },
        SessionState {
            commands: Default::default(),
            meta: meta(),
            messages: Vec::new(),
            earlier: Vec::new(),
            preserved_usage: Vec::new(),
            selection: selection(),
            mode: PermissionMode::Default.into(),
            checkpoints: Vec::new(),
            start: rust_cli_kernel_api::session_api::StartSource::Startup,
            start_held: false,
            permission_grant: None,
            execution_worktree: None,
            turn: None,
            last_turn_failed: false,
            child_live: None,
            title_pending: true,
            title_source: None,
            goal_target: None,
            goal_verifications: Vec::new(),
            message_models: Default::default(),
            tool_displays: Default::default(),
            marks: Default::default(),
        },
        Opened::Loaded,
    )
}

/// The stall reminder text, as the agents crate builds it (the banner, then the tags and the sentence).
const STALL_TEXT: &str = "[SYSTEM NOTIFICATION - NOT USER INPUT]\nThis is an automated status report about a background agent, NOT a message from the user.\nDo NOT interpret this as user acknowledgement, confirmation, or response to any pending question.\n\n<background-agent-stall>\n  <task-id>agent_1</task-id>\n</background-agent-stall>\n\nBackground agent \"x\" (agent_1) has been running for 15 minutes and has made no progress for 15 minutes.";

/// W7-7c: a workflow run's notice opens an idle session's turn with its raw text, is never acknowledged, is not background
/// work, and emits no `BackgroundWork` (Node's workflow notices are not terminal; 9.38).
#[tokio::test]
async fn a_workflow_notice_opens_a_turn_with_its_raw_text_and_is_never_acked() {
    let scope = TaskScope::root("test", |_| {});
    let (sender, receiver) = mpsc::unbounded_channel();
    let signals = Arc::new(FakeSignals {
        receiver: Mutex::new(Some(receiver)),
        acked: Mutex::default(),
        background: Mutex::default(),
    });
    let session = open_with(signals.clone(), &scope).await;
    let mut events = session.subscribe(Some(0));
    sender
        .send(AgentSignal::WorkflowNotice {
            text: STALL_TEXT.to_owned(),
            workflow: None,
        })
        .unwrap();
    let seen = until_finished(&mut events, 1).await;
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, KernelEvent::BackgroundWork { .. })),
        "a workflow notice is not background work"
    );
    let view = session.view().await.unwrap();
    let notices: Vec<&Message> = view
        .messages
        .iter()
        .filter(|message| matches!(message, Message::User(user) if user.origin == UserOrigin::Meta { source: "task-notification".to_owned() }))
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(
        matches!(notices[0], Message::User(user) if matches!(user.content.as_slice(), [ContentBlock::Text { text }] if text == STALL_TEXT)),
        "the turn carries the raw notice text, with no wrapper"
    );
    assert!(
        signals.acked.lock().unwrap().is_empty(),
        "a workflow notice is never acknowledged"
    );
}

/// A no-progress reminder is a lane notice: it opens a turn with its raw text, is never acknowledged, is not background
/// work, and emits no `BackgroundWork` (Node's stall command is not a terminal notice; specs/fork-rust-agent-parity.md).
#[tokio::test]
async fn a_stall_reminder_opens_a_turn_with_its_raw_text_and_is_never_acked() {
    let scope = TaskScope::root("test", |_| {});
    let (sender, receiver) = mpsc::unbounded_channel();
    let signals = Arc::new(FakeSignals {
        receiver: Mutex::new(Some(receiver)),
        acked: Mutex::default(),
        background: Mutex::default(),
    });
    let session = open_with(signals.clone(), &scope).await;
    let mut events = session.subscribe(Some(0));
    sender
        .send(AgentSignal::Stall(
            rust_cli_kernel_api::agents::AgentStall {
                execution_id: String::new(),
                agent: AgentId::new("agent_1"),
                text: STALL_TEXT.to_owned(),
                execution: 0,
                progress_ms: 0,
            },
        ))
        .unwrap();
    let seen = until_finished(&mut events, 1).await;
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, KernelEvent::BackgroundWork { .. })),
        "a stall reminder is not background work"
    );
    let view = session.view().await.unwrap();
    let notices: Vec<&Message> = view
        .messages
        .iter()
        .filter(|message| matches!(message, Message::User(user) if user.origin == UserOrigin::Meta { source: "task-notification".to_owned() }))
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(
        matches!(notices[0], Message::User(user) if matches!(user.content.as_slice(), [ContentBlock::Text { text }] if text == STALL_TEXT)),
        "the turn carries the raw reminder text, with no wrapper"
    );
    assert!(
        signals.acked.lock().unwrap().is_empty(),
        "a reminder is never acknowledged"
    );
}

#[tokio::test]
async fn a_workflow_notices_payload_is_kept_on_the_message_that_opens_its_turn() {
    let scope = TaskScope::root("test", |_| {});
    let (sender, receiver) = mpsc::unbounded_channel();
    let signals = Arc::new(FakeSignals {
        receiver: Mutex::new(Some(receiver)),
        acked: Mutex::default(),
        background: Mutex::default(),
    });
    let session = open_with(signals.clone(), &scope).await;
    let mut events = session.subscribe(Some(0));
    let payload =
        serde_json::json!({"workflowBlocked": {"questions": 1, "holes": 0, "sinceMs": 5}});
    sender
        .send(AgentSignal::WorkflowNotice {
            text: STALL_TEXT.to_owned(),
            workflow: Some(payload.clone()),
        })
        .unwrap();
    until_finished(&mut events, 1).await;
    let view = session.view().await.unwrap();
    let carried: Vec<Option<serde_json::Value>> = view
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user)
                if user.origin
                    == UserOrigin::Meta {
                        source: "task-notification".to_owned(),
                    } =>
            {
                Some(user.workflow_meta.clone())
            }
            _ => None,
        })
        .collect();
    // The payload reaches the message as a sidecar, not as text (9.51, W8d).
    assert_eq!(carried, vec![Some(payload)]);
}
