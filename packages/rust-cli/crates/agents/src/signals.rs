//! 发给会话 actor 的信号（docs/specs/rust-cli/agents.md §5、§5.3）：后台子代理的终态通知与任务清单变化。
//!
//! 通知在 ack 之前一直留在这里：重新订阅时再次送达（至少一次）；会话 actor 提交消息后才 ack。
//!
//! 缺陷修复（审查 R1-18）：原来每个订阅者一个无界通道，消费方（会话 actor）慢时信号在通道里无限堆积，订阅者
//! 不再读又不释放流时也一样。现在没有队列：订阅流按会话的状态拉取（与 env-local 的后台命令通知相同的模式），
//! 状态本身有界——
//! - 通知是必须送达的事实，留到 ack（数量就是还没处理的后台子代理数），一条都不丢；
//! - 任务清单是可重建的快照，只留最新一份，消费方没读到的旧版本直接被新版本替换。
//!
//! 两类信号按到达顺序交出（共用一个顺序号），替换掉的任务清单不再占位置。

use rust_cli_base::sync::LockUnpoisoned;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use rust_cli_kernel_api::agents::{AgentNotice, AgentSignal, AgentStall};
use rust_cli_kernel_api::env_shell::BackgroundStatus;
use rust_cli_kernel_api::ids::{AgentId, SessionId};
use serde_json::Value;
use tokio::sync::watch;

#[derive(Default)]
struct Channel {
    /// 通知的 seq（ack 用，从 1 起连续编号）。
    next_seq: u64,
    /// 通知与任务清单共用的到达顺序号。
    next_order: u64,
    /// 还没 ack 的通知与它的到达顺序。
    pending: Vec<(u64, AgentNotice)>,
    /// 最新的任务清单与它的到达顺序。
    tasks: Option<(u64, Value)>,
    /// 无进展提醒（不 ack，不计入 `pending`）：交给订阅方时就从这里取走。
    stalls: Vec<(u64, AgentStall)>,
    /// 子代理发给这个会话的消息（RespondToCoordinator；不 ack）：交给订阅方时从这里取走。
    messages: Vec<(u64, String, Option<String>)>,
    /// 工作流 run 的模型可见通知（9.38，W7-7c；不 ack，不计入后台工作）：交给订阅方时从这里取走。
    workflows: Vec<(u64, String, Option<serde_json::Value>)>,
}

impl Channel {
    fn order(&mut self) -> u64 {
        self.next_order += 1;
        self.next_order
    }
}

struct Inner {
    channels: Mutex<HashMap<SessionId, Channel>>,
    /// 任何会话有新信号时加一；订阅流据此醒来，再查自己的会话。
    changed: watch::Sender<u64>,
}

#[derive(Clone)]
pub(crate) struct Hub(Arc<Inner>);

impl Default for Hub {
    fn default() -> Self {
        Self(Arc::new(Inner {
            channels: Mutex::default(),
            changed: watch::channel(0).0,
        }))
    }
}

/// 一个订阅已经交出的位置。
struct Cursor {
    inner: Arc<Inner>,
    session: SessionId,
    /// 已交出的最大到达顺序。
    delivered: u64,
    /// 订阅之前已有的任务清单不交出（原来只送给当时的订阅者）。
    tasks_before: u64,
}

fn lock(inner: &Inner) -> MutexGuard<'_, HashMap<SessionId, Channel>> {
    inner.channels.lock_unpoisoned()
}

/// 下一个要交出的信号：通知、任务清单与无进展提醒里到达顺序最小、还没交出的一个。交出的提醒从通道取走。
fn next_signal(channel: &mut Channel, cursor: &Cursor) -> Option<(u64, AgentSignal)> {
    let notice = channel
        .pending
        .iter()
        .find(|(order, _)| *order > cursor.delivered)
        .map(|(order, notice)| (*order, AgentSignal::Notice(notice.clone())));
    let tasks = channel
        .tasks
        .as_ref()
        .filter(|(order, _)| *order > cursor.delivered.max(cursor.tasks_before))
        .map(|(order, tasks)| {
            let tasks = tasks.clone();
            (*order, AgentSignal::TasksChanged { tasks })
        });
    let stall = channel
        .stalls
        .iter()
        .find(|(order, _)| *order > cursor.delivered)
        .map(|(order, stall)| (*order, AgentSignal::Stall(stall.clone())));
    let message = channel
        .messages
        .iter()
        .find(|(order, _, _)| *order > cursor.delivered)
        .map(|(order, text, execution)| {
            (
                *order,
                AgentSignal::SubagentMessage {
                    text: text.clone(),
                    off_peak_execution: execution.clone(),
                },
            )
        });
    let workflow = channel
        .workflows
        .iter()
        .find(|(order, _, _)| *order > cursor.delivered)
        .map(|(order, text, workflow)| {
            (
                *order,
                AgentSignal::WorkflowNotice {
                    text: text.clone(),
                    workflow: workflow.clone(),
                },
            )
        });
    let (order, signal) = [notice, tasks, stall, message, workflow]
        .into_iter()
        .flatten()
        .min_by_key(|(order, _)| *order)?;
    if matches!(signal, AgentSignal::Stall(_)) {
        channel.stalls.retain(|(stalled, _)| *stalled != order);
    }
    if matches!(signal, AgentSignal::SubagentMessage { .. }) {
        channel.messages.retain(|(sent, _, _)| *sent != order);
    }
    if matches!(signal, AgentSignal::WorkflowNotice { .. }) {
        channel.workflows.retain(|(sent, _, _)| *sent != order);
    }
    Some((order, signal))
}

async fn next(mut cursor: Cursor) -> Option<(AgentSignal, Cursor)> {
    let mut changed = cursor.inner.changed.subscribe();
    loop {
        changed.borrow_and_update();
        // 找与取走在同一把锁里：提醒只交出一次。
        let found = lock(&cursor.inner)
            .get_mut(&cursor.session)
            .and_then(|channel| next_signal(channel, &cursor));
        if let Some((order, signal)) = found {
            cursor.delivered = order;
            return Some((signal, cursor));
        }
        // 发送方在 `Inner` 里，订阅流持有它，所以不会关闭。
        if changed.changed().await.is_err() {
            return None;
        }
    }
}

impl Hub {
    fn channels(&self) -> MutexGuard<'_, HashMap<SessionId, Channel>> {
        lock(&self.0)
    }

    fn wake(&self) {
        self.0.changed.send_modify(|count| *count += 1);
    }

    /// 先给出还没有 ack 的通知，再给新的信号。
    pub(crate) fn subscribe(&self, session: &SessionId) -> BoxStream<'static, AgentSignal> {
        let tasks_before = self
            .channels()
            .get(session)
            .and_then(|channel| channel.tasks.as_ref().map(|(order, _)| *order))
            .unwrap_or(0);
        let cursor = Cursor {
            inner: self.0.clone(),
            session: session.clone(),
            delivered: 0,
            tasks_before,
        };
        futures_util::stream::unfold(cursor, next).boxed()
    }

    /// 记下一条通知并唤醒订阅者；返回它的 seq。
    pub(crate) fn notify(
        &self,
        session: &SessionId,
        agent: AgentId,
        status: BackgroundStatus,
        text: String,
        off_peak_execution: Option<String>,
    ) -> u64 {
        let seq = {
            let mut channels = self.channels();
            let channel = channels.entry(session.clone()).or_default();
            channel.next_seq += 1;
            let notice = AgentNotice {
                seq: channel.next_seq,
                agent,
                status,
                text,
                off_peak_execution,
            };
            let order = channel.order();
            channel.pending.push((order, notice));
            channel.next_seq
        };
        self.wake();
        seq
    }

    /// 无进展提醒（Node `enqueueBackgroundTaskNotification` 的 stall 命令）：记下并唤醒订阅者。不进 `pending`，
    /// 所以不算后台工作，也不要求 ack。
    pub(crate) fn stall(&self, session: &SessionId, stall: AgentStall) {
        {
            let mut channels = self.channels();
            let channel = channels.entry(session.clone()).or_default();
            let order = channel.order();
            channel.stalls.push((order, stall));
        }
        self.wake();
    }

    /// 子代理的消息进了父会话的信号通道（RespondToCoordinator 的“已排队”）。不进 `pending`：不算后台工作，也不 ack；
    /// 会话的 actor 交出时取走它。返回它在通道里的顺序号。
    pub(crate) fn subagent_message(
        &self,
        session: &SessionId,
        text: String,
        off_peak_execution: Option<String>,
    ) -> u64 {
        let order = {
            let mut channels = self.channels();
            let channel = channels.entry(session.clone()).or_default();
            let order = channel.order();
            channel.messages.push((order, text, off_peak_execution));
            order
        };
        self.wake();
        order
    }

    /// 工作流 run 的模型可见通知（9.38，W7-7c；run 结束时的终态通知，9.51）：进 `workflows`，不进 `pending`：不算后台工作，也不要求 ack；交出时取走。
    pub(crate) fn workflow_notice(
        &self,
        session: &SessionId,
        text: String,
        workflow: Option<serde_json::Value>,
    ) {
        {
            let mut channels = self.channels();
            let channel = channels.entry(session.clone()).or_default();
            let order = channel.order();
            channel.workflows.push((order, text, workflow));
        }
        self.wake();
    }

    /// 换上最新的任务清单（旧的没交出就被替换：快照可重建）。
    pub(crate) fn tasks_changed(&self, session: &SessionId, tasks: Value) {
        {
            let mut channels = self.channels();
            let channel = channels.entry(session.clone()).or_default();
            let order = channel.order();
            channel.tasks = Some((order, tasks));
        }
        self.wake();
    }

    pub(crate) fn ack(&self, session: &SessionId, seq: u64) {
        if let Some(channel) = self.channels().get_mut(session) {
            channel.pending.retain(|(_, notice)| notice.seq != seq);
        }
    }

    /// Fork: drops the channel of an erased session; returns how many notices it still held.
    pub(crate) fn forget(&self, session: &SessionId) -> usize {
        self.channels()
            .remove(session)
            .map_or(0, |channel| channel.pending.len())
    }

    /// 通知还没有 ack 的子代理。
    pub(crate) fn pending(&self, session: &SessionId) -> Vec<AgentId> {
        self.channels()
            .get(session)
            .map_or_else(Vec::new, |channel| {
                channel
                    .pending
                    .iter()
                    .map(|(_, notice)| notice.agent.clone())
                    .collect()
            })
    }
}

#[cfg(test)]
#[path = "signals_tests.rs"]
mod tests;
