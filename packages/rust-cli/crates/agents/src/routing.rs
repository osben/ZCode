//! 子代理通知的去向（docs/specs/rust-cli/agents.md §5.1）：收件人、keepalive、停放后的唤醒与送顶层会话。
//!
//! 判断与转移都在 `live::Live` 的一把锁里完成；送顶层会话时在同一把锁里交给 `signals::Hub`（锁的顺序总是 Live →
//! Hub，没有反过来的）。所以 `-p` 判断“没有后台工作”时，一条通知要么还挂在某个在跑或停放的子代理
//! 上，要么已在 `signals::Hub` 里等 ack，没有两头都看不到的空档。要续跑的子代理在锁里先转成 Running，锁外再
//! 提交续跑消息、启动后台运行。

use std::sync::Arc;

use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::ids::{AgentId, SessionId, ToolUseId};
use rust_cli_kernel_api::message::UserOrigin;
use rust_cli_kernel_api::orchestration::QueryError;
use rust_cli_prompts::agents as texts;

use crate::Core;
use crate::live::{AgentState, Agents, LiveAgent, Mail, Notice};
use crate::report::{self, Ending, Report};
use crate::signals::Hub;
use crate::spawn::{self, Finished};

/// 续跑时的第一条消息。
enum Resume {
    /// 发给它的通知（信封，按到达顺序）：一条 meta user 消息（来源 `task-notification`）。
    Notices(Vec<String>),
    /// SendMessage 排进来、上次运行没取走的消息（stranded）：人类来源的 user 消息。
    Message(String),
}

/// 要续跑的子代理与它的第一条消息。
pub(crate) struct Wake {
    agent: LiveAgent,
    resume: Resume,
}

/// 一次运行结束后的去向。
pub(crate) struct Settle {
    /// 没有结束：停放，或带着遗留的通知立即续跑（前台调用都回“已启动”）。
    pub(crate) parked: bool,
    pub(crate) wakes: Vec<Wake>,
    /// Fork: how the run ended: `Killed` once a stop was accepted, whatever the query returned.
    pub(crate) ending: Ending,
}

/// 还有 owner 是 `owner`、在跑或停放的后台子代理（`agent:<id>` keepalive）。
fn has_live_children(agents: &Agents, owner: &AgentId) -> bool {
    agents
        .values()
        .any(|agent| agent.owner.as_ref() == Some(owner) && agent.background && agent.is_live())
}

/// 推迟的保活（§5.1 第 3 条）：有 owner 是它、在跑或停放的后台子代理，或在跑的 monitor（工作线 F83，§5.3）。只在交互
/// 模式（agents.md §5.1 第 5 条）；`-p` 没有这种保活。
fn deferred(core: &Core, agents: &Agents, id: &AgentId) -> bool {
    core.keep_alive && (has_live_children(agents, id) || core.monitors.owns(id))
}

/// Fork: a notice of a command the ended agent's own child session ran (`delivered` records the commands whose notice
/// reached it). Node seals a subagent runtime when its run reaches the terminal and drops the Bash notices that arrive
/// after (`shouldSuppressSealedSubagentBashNotification`, specs/fork-rust-subagent-bash-seal.md), so these are neither
/// resumed with nor sent on to the top-level session.
fn is_own_command_notice(entry: &LiveAgent, notice: &Notice) -> bool {
    entry.delivered.contains(&notice.from)
}

/// Fork (slice 3 layer B): the off-peak run the ended agent belongs to, stamped on its notice (Node stamps the queued
/// command with the source task's `offPeakExecutionId`).
fn execution_of(agents: &Agents, agent: &AgentId) -> Option<String> {
    agents
        .get(agent)
        .and_then(|entry| entry.off_peak_execution.clone())
}

/// The Agent call the ended agent came from (Node's `parentToolCallId` on the notification command).
fn tool_use_of(agents: &Agents, agent: &AgentId) -> Option<String> {
    agents
        .get(agent)
        .and_then(|entry| entry.tool_use.as_ref())
        .map(|id| id.as_str().to_owned())
}

fn to_root(
    hub: &Hub,
    execution: Option<String>,
    tool_use: Option<String>,
    root: &SessionId,
    notice: Notice,
) {
    let text = texts::notification_wrap(&notice.envelope);
    let agent = notice.from.clone();
    let seq = hub.notify(root, notice.from, notice.status, text, execution);
    crate::enqueue_log::notice(root, &agent, tool_use.as_deref(), seq);
}

/// 把通知送给 owner（§5.1 第 2 条）：在跑进邮箱；停放就续跑；已结束、不存在或没有 owner 时送顶层会话。
pub(crate) fn deliver(
    agents: &mut Agents,
    hub: &Hub,
    ids: &dyn rust_cli_kernel_api::clock::Ids,
    owner: Option<&AgentId>,
    root: &SessionId,
    notice: Notice,
) -> Option<Wake> {
    let execution = execution_of(agents, &notice.from);
    let tool_use = tool_use_of(agents, &notice.from);
    let Some(entry) = owner.and_then(|owner| agents.get_mut(owner)) else {
        to_root(hub, execution, tool_use, root, notice);
        return None;
    };
    match &mut entry.state {
        AgentState::Running { mailbox, .. } => {
            mailbox.push(Mail::Notice(notice));
            None
        }
        AgentState::Parked { .. } => {
            // 修正（2026-11-05）：被通知唤醒的续跑不属于派生它的那次 Agent 调用，之后的完成通知不带 `<tool-use-id>`
            // （agents.md §5）；以前这里留着它，第二次通知多一行。同 SendMessage 留下的消息续跑（`settle` 清掉它）。
            entry.tool_use = None;
            entry.begin_run(Abort::new(), Vec::new(), ids.execution());
            Some(Wake {
                agent: entry.clone(),
                resume: Resume::Notices(vec![notice.envelope]),
            })
        }
        AgentState::Finished(_) => {
            to_root(hub, execution, tool_use, root, notice);
            None
        }
    }
}

fn notice_of(
    agent: &LiveAgent,
    ending: Ending,
    report: &Report,
    error: Option<&str>,
    keepalive: bool,
) -> Notice {
    let ending = match ending {
        Ending::Killed if agent.stopped_by_user => Ending::KilledByUser,
        other => other,
    };
    // A stopped run reports nothing: Node builds the killed notification without the run's result (core `runner.ts`)
    // and leaves out its usage (`completion-notification.ts`). This covers a query that already returned its report
    // when a stop claimed the ending before the run settled. Upstream's `KilledParked` (TUI) keeps the parked report.
    let stopped = Report::default();
    let report = if matches!(ending, Ending::Killed | Ending::KilledByUser) {
        &stopped
    } else {
        report
    };
    Notice {
        from: agent.agent.clone(),
        status: ending.status(),
        envelope: report::envelope(
            agent.agent.as_str(),
            agent.tool_use.as_ref().map(ToolUseId::as_str),
            &agent.description,
            ending,
            report,
            error,
            keepalive,
        ),
    }
}

/// 一次运行结束（§5.1 第 3、4 条）：停放、带着遗留通知续跑，或结束并送出自己的通知。
pub(crate) async fn settle(core: &Core, id: &AgentId, finished: &Finished) -> Settle {
    let error = finished.failure(core.node_desktop);
    core.live.with(|agents| {
        let Some(entry) = agents.get(id).cloned() else {
            return Settle {
                parked: false,
                wakes: Vec::new(),
                ending: finished.ending,
            };
        };
        let (aborted, mut leftover, mut stranded) = match &entry.state {
            AgentState::Running { abort, mailbox } => {
                let mut notices = Vec::new();
                let mut messages = Vec::new();
                for mail in mailbox {
                    match mail {
                        Mail::Notice(notice) => notices.push(notice.clone()),
                        Mail::Message(text) => messages.push(text.clone()),
                        // Open gap (spec `fork-rust-subagent-runtime-config.md`): a child's message left at the end of the run
                        // is not resumed yet, so it is reported, not delivered.
                        Mail::SubagentMessage(_) => {
                            tracing::warn!(agent = %id, "a subagent message arrived after its parent's last tool boundary");
                        }
                    }
                }
                (abort.is_aborted(), notices, messages)
            }
            AgentState::Parked { .. } | AgentState::Finished(_) => (false, Vec::new(), Vec::new()),
        };
        // Fork: an accepted stop claims the ending. Node takes `killed` before it aborts and the completion keeps it
        // (core `runner.ts`), so a run whose query had already returned when the stop came still ends as stopped.
        let (ending, error) = if aborted {
            (Ending::Killed, None)
        } else {
            (finished.ending, error.clone())
        };
        // Fork: an erased agent's run ends here (it slipped past the erase guard, see `end_erased`): no parking, no
        // resume, and its leftover notices and stranded messages are dropped with its session; only a live owner hears
        // of it.
        if entry.erased {
            if let Some(slot) = agents.get_mut(id) {
                slot.state = AgentState::Finished(ending);
            }
            let notice = notice_of(&entry, ending, &finished.report, error.as_deref(), false);
            // A foreground run's owner hears of it from its own Agent call, as on the normal path.
            let wakes = if entry.background {
                to_live_owner(agents, &core.hub, core.ports.ids.as_ref(), &entry, notice)
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
            return Settle {
                parked: false,
                wakes,
                ending,
            };
        }
        let stopped = ending == Ending::Killed;
        // 被中止时 SendMessage 留下的消息丢弃（停止时清掉发给它的排队命令）。
        // Fork: the messages that arrived after the stop claimed the run resume it below, after its killed notice, as
        // Node resumes a killed agent a message reaches (core `runner.ts`).
        let mut resumer = None;
        if stopped {
            stranded = entry
                .late_messages
                .iter()
                .map(|(message, _)| message.clone())
                .collect();
            // On the desktop the resumed run belongs to the SendMessage call that resumed it (Node's resume carries
            // that call's `<tool-use-id>`, core `runner.ts`); the TUI's resumes belong to no call.
            if core.node_desktop {
                resumer = entry
                    .late_messages
                    .first()
                    .map(|(_, sender)| sender.clone());
            }
        }
        // Fork: the child is sealed from here on (Node `sealBackgroundTaskNotifications` in the runner's `finally`): the
        // notices of its own background commands that were not merged at a tool boundary are dropped, and a command
        // still running no longer keeps the agent parked. Its later notice is dropped by the forwarder
        // (`shell_notices::forward`). Before 2026-12-01 such a command parked the agent and its notice woke it.
        let before = leftover.len();
        leftover.retain(|notice| !is_own_command_notice(&entry, notice));
        let sealed = before - leftover.len();
        if sealed > 0 {
            tracing::info!(
                event = "agents.subagent_notice.sealed",
                agent = %id,
                dropped = sealed as u64,
                "the command notices left in a finished subagent's mailbox were dropped"
            );
        }
        // 后台子代理与 monitor 的保活推迟自己的通知（只在交互模式）。
        let deferred = deferred(core, agents, id);
        if !stopped && deferred && stranded.is_empty() {
            let mut wakes = Vec::new();
            if let Some(slot) = agents.get_mut(id) {
                // 前台子代理转成后台，之后的续跑按后台工具集。
                slot.background = true;
                if leftover.is_empty() {
                    // The own notice waits for the keepalive to end (`release`).
                    slot.state = AgentState::Parked {
                        report: finished.report.clone(),
                        notified: false,
                    };
                } else {
                    // 停放的子代理有排着的通知就立即续跑（唤醒）。先换上新的运行状态再
                    // 取快照：续跑用快照里的 Abort，TaskStop 中止的是条目里的同一个。
                    // 续跑不属于派生它的那次 Agent 调用，之后的通知不带 `<tool-use-id>`（同 `deliver`）。
                    slot.tool_use = None;
                    slot.begin_run(Abort::new(), Vec::new(), core.ports.ids.execution());
                    wakes.push(Wake {
                        agent: slot.clone(),
                        resume: Resume::Notices(
                            leftover.into_iter().map(|notice| notice.envelope).collect(),
                        ),
                    });
                }
            }
            return Settle {
                parked: true,
                wakes,
                ending,
            };
        }
        // 结束：没来得及并入的通知送顶层会话，再送出自己的通知。
        for notice in leftover {
            let execution = execution_of(agents, &notice.from);
            let tool_use = tool_use_of(agents, &notice.from);
            to_root(&core.hub, execution, tool_use, &entry.root, notice);
        }
        if let Some(slot) = agents.get_mut(id) {
            slot.state = AgentState::Finished(ending);
            // A stopped run keeps no report (Node's killed task has no result); TaskOutput reads this one.
            slot.result = (!matches!(ending, Ending::Killed | Ending::KilledByUser))
                .then(|| finished.report.text.clone());
        }
        let mut wakes = Vec::new();
        if entry.background {
            let notice = notice_of(&entry, ending, &finished.report, error.as_deref(), false);
            wakes.extend(deliver(
                agents,
                &core.hub,
                core.ports.ids.as_ref(),
                entry.owner.as_ref(),
                &entry.root,
                notice,
            ));
        }
        // 修正（L18）：以前 SendMessage 排进来、运行结束前没在工具边界取走的消息随运行结束丢了。现在
        // 完成时 `pendingMessages` 不空就用第一条续跑（后台），其余留给
        // 续跑的工具边界；自己的通知照常先送出（每次停下都通知）。
        if !stranded.is_empty()
            && let Some(slot) = agents.get_mut(id)
        {
            let first = stranded.remove(0);
            slot.background = true;
            slot.tool_use = resumer;
            // The resumed run is a new run: the stop's attribution was its predecessor's.
            slot.stopped_by_user = false;
            slot.begin_run(
                Abort::new(),
                stranded.into_iter().map(Mail::Message).collect(),
                core.ports.ids.execution(),
            );
            wakes.push(Wake {
                agent: slot.clone(),
                resume: Resume::Message(first),
            });
        }
        Settle {
            parked: false,
            wakes,
            ending,
        }
    })
}

/// 一个保活原因没了（agents.md §5.3 第 3 条：最后一个 monitor 结束）：停放着、没有别的后台子代理与 monitor 的子代理以
/// 最后一次运行的报告结束。推迟的通知这时送出；已经送过的不再送。没有要做的时候为空。
/// Fork: a child's own background command no longer keeps an agent parked (specs/fork-rust-subagent-bash-seal.md), so
/// nothing but a live child agent or a monitor holds a parked agent.
pub(crate) async fn release(core: &Core, id: &AgentId) -> Vec<Wake> {
    core.live.with(|agents| {
        let Some(entry) = agents.get(id).cloned() else {
            return Vec::new();
        };
        let AgentState::Parked { report, notified } = &entry.state else {
            return Vec::new();
        };
        if deferred(core, agents, id) {
            return Vec::new();
        }
        if let Some(slot) = agents.get_mut(id) {
            slot.state = AgentState::Finished(Ending::Completed);
        }
        if *notified {
            return Vec::new();
        }
        let notice = notice_of(&entry, Ending::Completed, report, None, false);
        deliver(
            agents,
            &core.hub,
            core.ports.ids.as_ref(),
            entry.owner.as_ref(),
            &entry.root,
            notice,
        )
        .into_iter()
        .collect()
    })
}

/// TaskStop 停放的子代理（§5.1 第 7 条）：结束，通知带最后的报告与用量（`killedBy` 缺省
/// `user`）。不是停放状态时返回 None。
/// Fork: it ends only while it is still parked in `execution`, checked in the same lock section as the transition
/// (Node rechecks the execution and claims the task synchronously).
/// `ending` is upstream's `KilledParked`, or (node_desktop) `Killed` / `KilledByUser`, which carry no report.
pub(crate) fn stop_parked(
    core: &Core,
    id: &AgentId,
    execution: u64,
    ending: Ending,
) -> Option<Vec<Wake>> {
    core.live.with(|agents| {
        if agents
            .get(id)
            .is_none_or(|entry| entry.shown.execution != execution)
        {
            return None;
        }
        let (entry, notice) = end_parked(agents, id, ending)?;
        Some(
            deliver(
                agents,
                &core.hub,
                core.ports.ids.as_ref(),
                entry.owner.as_ref(),
                &entry.root,
                notice,
            )
            .into_iter()
            .collect(),
        )
    })
}

/// Ends a parked agent as stopped (`KilledParked`) and returns it with its notice, still to be delivered. None when it
/// is not parked.
fn end_parked(agents: &mut Agents, id: &AgentId, ending: Ending) -> Option<(LiveAgent, Notice)> {
    let entry = agents.get(id).cloned()?;
    let AgentState::Parked { report, .. } = &entry.state else {
        return None;
    };
    // `notice_of` drops the parked report for the desktop's `Killed` / `KilledByUser`.
    let notice = notice_of(&entry, ending, report, None, false);
    if let Some(slot) = agents.get_mut(id) {
        slot.state = AgentState::Finished(ending);
    }
    Some((entry, notice))
}

/// Fork: `sessions` were erased (`session/eraseTree`). Every agent whose child session is among them is marked erased
/// (no longer addressable), a finished one too. A parked one ends now, as a user stop of a parked agent does and as Node's close of
/// an erased session's runtime cancels it. The ending reaches only an owner that is not erased itself, so an owner
/// parked on an erased child resumes instead of waiting for it forever. A running one is not aborted: the erase guard
/// refuses a tree with a running subagent (Node parity, `running_agent_sessions`), so one reaches here only when it
/// started between the guard and the row erase; its run settles as erased. Called under the Live lock; the wakes run
/// outside.
pub(crate) fn end_erased(
    agents: &mut Agents,
    hub: &Hub,
    ids: &dyn rust_cli_kernel_api::clock::Ids,
    sessions: &[SessionId],
) -> Vec<Wake> {
    // Every entry of an erased child is marked, a finished one too: SendMessage would restart it into the deleted
    // session. Only a parked one also ends here (`end_parked` leaves the others).
    let erased: Vec<AgentId> = agents
        .values()
        .filter(|agent| sessions.contains(&agent.child))
        .map(|agent| agent.agent.clone())
        .collect();
    let mut notices = Vec::new();
    for id in &erased {
        let Some(entry) = agents.get_mut(id) else {
            continue;
        };
        entry.erased = true;
        notices.extend(end_parked(agents, id, Ending::KilledParked));
    }
    let mut wakes = Vec::new();
    for (entry, notice) in notices {
        wakes.extend(to_live_owner(agents, hub, ids, &entry, notice));
    }
    wakes
}

/// Fork: an erased agent's notice goes to its owner only when that owner exists and is not erased (an owner that
/// finished meanwhile hands it to its top-level session, which then is not erased either); otherwise it is dropped.
fn to_live_owner(
    agents: &mut Agents,
    hub: &Hub,
    ids: &dyn rust_cli_kernel_api::clock::Ids,
    entry: &LiveAgent,
    notice: Notice,
) -> Option<Wake> {
    let owner = entry.owner.as_ref()?;
    if agents.get(owner).is_none_or(|owner| owner.erased) {
        return None;
    }
    deliver(agents, hub, ids, Some(owner), &entry.root, notice)
}

/// 续跑：在子会话里提交第一条消息（通知是 meta、来源 `task-notification`；留下的 SendMessage 消息是人类
/// 来源），再在后台跑。提交失败时按失败结束，通知照常送出。
pub(crate) async fn wake(core: &Arc<Core>, wakes: Vec<Wake>) {
    for Wake { agent, resume } in wakes {
        let (prompt, origin) = match resume {
            Resume::Notices(envelopes) => (
                texts::notification_wrap(&envelopes.join("\n\n")),
                UserOrigin::Meta {
                    source: rust_cli_kernel_api::hooks::queued_command::TASK_NOTIFICATION
                        .to_owned(),
                },
            ),
            // 续跑时按来自父代理的消息包一层说明（`The coordinator sent a message while you were
            // working:` …），作为 user 消息。
            Resume::Message(text) => (
                rust_cli_prompts::texts::render(texts::stranded_message(), &[("message", &text)]),
                UserOrigin::Human,
            ),
        };
        match spawn::resume(core, &agent, &prompt, origin, None).await {
            Ok(opening) => spawn::background(core, agent, opening),
            Err(error) => {
                tracing::warn!(agent = %agent.agent, %error, "the parked agent could not resume");
                let finished = Finished {
                    ending: Ending::Failed,
                    report: Report::default(),
                    stats: Default::default(),
                    error: Some(QueryError::Store(error)),
                };
                let settled = settle(core, &agent.agent, &finished).await;
                Box::pin(wake(core, settled.wakes)).await;
            }
        }
    }
}

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;
