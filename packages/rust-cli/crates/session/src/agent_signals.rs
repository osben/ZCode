//! 子代理的信号（docs/specs/rust-cli/agents.md §5）：后台子代理的终态通知与任务清单变化。
//!
//! 与后台命令的通知（[`crate::notices`]）同一个模式：actor 直接持有信号流，在同一个 `select!` 里处理，
//! 所以输入、后台命令通知与子代理通知只有一个 owner。两种通知进同一条 next 通道（[`crate::lane`]），
//! 按到达顺序在工具边界并入或开回合；提交之后才 ack（至少一次，重复的按对话里同文本的消息去掉）。

use rust_cli_kernel_api::agents::{AgentNotice, AgentSignal, AgentStall};
use rust_cli_kernel_api::ids::ShellTaskId;
use rust_cli_kernel_api::session_api::KernelEvent;

use crate::actor::Actor;
use crate::inbox::LaneItem;
use crate::lane::Waiting;

/// The meta source of a subagent's message to its coordinator (Node's `subagent_message` carrier).
pub(crate) const SUBAGENT_MESSAGE_SOURCE: &str = "subagent_message";

/// 子代理的信号流（流结束后不再等它）。
pub(crate) type AgentStream = crate::watched::Watched<AgentSignal>;

impl Actor {
    pub(crate) async fn on_agent_signal(&mut self, signal: AgentSignal) {
        match signal {
            AgentSignal::TasksChanged { tasks } => {
                self.log.append(KernelEvent::TasksChanged { tasks });
            }
            AgentSignal::Notice(notice) => self.on_agent_notice(notice).await,
            AgentSignal::Stall(stall) => self.on_agent_stall(stall).await,
            AgentSignal::SubagentMessage {
                text,
                off_peak_execution,
            } => self.on_subagent_message(text, off_peak_execution).await,
            AgentSignal::WorkflowNotice { text, workflow } => {
                self.on_workflow_notice(text, workflow).await
            }
        }
    }

    /// A workflow run's model-visible notice (9.38, W7-7c; the run's terminal notice, 9.51): queued as a `next` item, merged at the next tool boundary, or it opens a turn when
    /// the session is idle. It is not background work and not acknowledged.
    /// Fork (9.51, W8d): a run's terminal notice comes through here too, with its `terminal` payload, and sorts with the
    /// terminal notifications.
    async fn on_workflow_notice(&mut self, text: String, workflow: Option<serde_json::Value>) {
        if self.closing.is_some() {
            return;
        }
        self.inbox
            .push_notice(Waiting::WorkflowNotice { text, workflow });
        if self.running.is_none() {
            self.start_next().await;
        }
    }

    /// A child's RespondToCoordinator message (Node `enqueueSubagentMessage`): queued as a `next` item, merged at the
    /// next tool boundary, or it opens a turn when the session is idle. It is not background work and not acknowledged.
    async fn on_subagent_message(&mut self, text: String, off_peak: Option<String>) {
        if self.closing.is_some() {
            return;
        }
        // Fork (slice 3 layer B): a message of a run's subagent after the run was cancelled is dropped (Node
        // `offPeakCancelled`) and otherwise carries the run's stamp.
        if off_peak
            .as_deref()
            .is_some_and(|run| self.off_peak_shells.is_cancelled(run))
        {
            return;
        }
        self.inbox
            .push_stamped(Waiting::SubagentMessage(text), off_peak);
        if self.running.is_none() {
            self.start_next().await;
        }
    }

    /// 无进展提醒（stall.rs）：进通道、空闲时开一轮，不记 `BackgroundWork`（Node 的 stall 命令不是终态通知），
    /// 也不 ack（`Hub` 已经在交出时取走）。
    async fn on_agent_stall(&mut self, stall: AgentStall) {
        if self.closing.is_some() {
            return;
        }
        self.inbox.push_notice(Waiting::Stall(stall));
        if self.running.is_none() {
            self.start_next().await;
        }
    }

    /// Node `shouldSuppressTaskNotificationRuntimeCommand` (stall branch): a queued reminder is dropped when it is about
    /// to drain and the run has moved on (finished, waiting, another run, or progress since). Called before the lane
    /// drains: at a turn start and at a steering claim.
    pub(crate) async fn prune_stalls(&mut self) {
        let stalls: Vec<AgentStall> = self
            .inbox
            .lane()
            .filter_map(|item| match item {
                LaneItem::Notice(notice) => match &notice.waiting {
                    Waiting::Stall(stall) => Some(stall.clone()),
                    _ => None,
                },
                LaneItem::Input(_) => None,
            })
            .collect();
        for stall in stalls {
            if !self.deps.agents.stall_current(&self.meta.id, &stall).await {
                self.inbox.drop_stall(&stall);
            }
        }
    }

    async fn on_agent_notice(&mut self, notice: AgentNotice) {
        // 关闭中不收（R1-1）：不 ack，通知留在 agents 里，会话再打开时送达。
        if self.closing.is_some() {
            return;
        }
        let work = notice.agent.to_string();
        let status = notice.status;
        if !self.enqueue_notice(Waiting::Agent(notice)).await {
            return;
        }
        self.log
            .append(KernelEvent::BackgroundWork { work, status });
        if self.running.is_none() {
            self.start_next().await;
        }
    }

    pub(crate) async fn ack_agent(&self, seq: u64) {
        self.deps.agents.ack(&self.meta.id, seq).await;
    }

    /// 还在跑或通知还没 ack 的后台子代理。与后台命令放在同一栏（后台任务是同一类）。
    pub(crate) async fn background_agents(&self) -> Vec<ShellTaskId> {
        self.deps
            .agents
            .background(&self.meta.id)
            .await
            .into_iter()
            .map(|agent| ShellTaskId::new(agent.as_str()))
            .collect()
    }
}
