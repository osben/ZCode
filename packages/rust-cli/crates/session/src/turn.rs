//! 回合内的逻辑：开始回合、处理主循环的提交请求、待回答的交互、回合收尾。
//!
//! 每条消息先提交到存储，成功后才进入内存历史并发出事件；提交失败时中止本回合并以失败收尾。

use rust_cli_kernel_api::abort::AbortReason;
use rust_cli_kernel_api::hooks::HookOutcome;
use rust_cli_kernel_api::ids::{CommandId, InteractionId};
use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::metering::{CallStatus, Metered, ModelCall, OutputSpeed};
use rust_cli_kernel_api::model::QuerySource;
use rust_cli_kernel_api::orchestration::{
    Answer, InteractionAnswer, InteractionRequest, OrchestrationError, QueryEvent, QueryStop,
    RunView,
};
use rust_cli_kernel_api::session_api::{Ack, KernelEvent, TurnOutcome};
use rust_cli_kernel_api::store::{Fact, StoreError};
use tokio::sync::{mpsc, oneshot};

use crate::actor::{Actor, Pending, Request, accepted, rejected};
use crate::lane::Waiting;
use crate::sink::SinkRequest;

/// Fork (9.51, W8d): one user message to write for a turn's notices: its content, origin, stall execution and workflow payload.
struct NoticeBlock {
    content: Vec<ContentBlock>,
    origin: UserOrigin,
    stall_execution: Option<String>,
    workflow_meta: Option<serde_json::Value>,
}

/// 工具请求的改动没能落库：原因是存储的原文。
/// Folds the tool results of `messages` (committed in order) into `launched`, the background commands whose notice waits
/// for the request after the launch result: a result that reports a launch (`launched_task`) adds its command; any other
/// tool result clears the set, because a tool ran after the launch and so the command had time to end inside the round
/// (specs/fork-rust-bash-notice-after-launch-ack.md).
fn note_launches(launched: &mut Vec<rust_cli_kernel_api::ids::ShellTaskId>, messages: &[Message]) {
    let results = messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => Some(&user.content),
            _ => None,
        })
        .flatten()
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content, *is_error)),
            _ => None,
        });
    for (content, is_error) in results {
        let task = (!is_error)
            .then(|| {
                content.iter().find_map(|item| match item {
                    rust_cli_kernel_api::message::ToolResultContent::Text { text } => {
                        rust_cli_kernel_api::env_shell::launched_task(text)
                    }
                    _ => None,
                })
            })
            .flatten();
        match task {
            Some(task) => launched.push(task),
            None => launched.clear(),
        }
    }
}

fn failed(error: StoreError) -> OrchestrationError {
    OrchestrationError::Failed {
        message: error.to_string(),
    }
}

/// footer 的 TPS（修复线 F105，docs/specs/rust-cli/tui-display.md §2.6）：只有完成的主回合请求才有；子代理、旁路与压缩
/// 请求、中断与失败的请求不更新。时刻都相对请求开始。
pub(crate) fn output_speed(call: &ModelCall) -> Option<OutputSpeed> {
    // 写法与子代理共用（kernel-api `OutputSpeed::of`，F112），这里只筛主回合。
    (call.source == QuerySource::MainThread)
        .then(|| OutputSpeed::of(call))
        .flatten()
}

impl Actor {
    /// Fork (parity step 4, item D): a completed model request is announced live once its usage row is stored (Node
    /// `model_request_completed`). Failed and cancelled requests are not announced.
    pub(crate) fn announce_completed(&self, call: ModelCall) {
        if call.status == CallStatus::Completed {
            self.log.append(KernelEvent::ModelRequestCompleted {
                call: Box::new(call),
            });
        }
    }
}

/// 成批进同一个回合的一条后续输入（修复线 L-A，query.md §4.3）。
#[derive(Debug)]
pub(crate) struct MorePrompt {
    pub(crate) text: String,
    /// Fork: the App input's intent; its quotes join `text` when the input is committed.
    pub(crate) intent: Option<Box<rust_cli_kernel_api::input_intent::InputIntent>>,
    /// 在工具边界已跑过的 UserPromptSubmit 结果。
    pub(crate) screened: Option<Box<HookOutcome>>,
}

/// 开启一个回合的输入。
pub(crate) enum TurnInput {
    Human {
        command: CommandId,
        text: String,
        /// 插话在并入点已跑过的 UserPromptSubmit 结果（query.md §4.1）；有值时不再跑 hook。
        screened: Option<Box<HookOutcome>>,
        /// 与它成批进这个回合的后续排队输入（修复线 L-A，query.md §4.3），按队列顺序。
        more: Vec<MorePrompt>,
        /// Fork: the App input's intent (`text` is the typed text).
        intent: Option<Box<rust_cli_kernel_api::input_intent::InputIntent>>,
    },
    /// 回合结束后还没并入的后台通知（命令与子代理，到达顺序）：连续的几条合成一个回合，每条一条
    /// meta user 消息、只调一次模型（docs/specs/rust-cli/query.md §5，通知合并）。
    Notices {
        notices: Vec<Waiting>,
        /// Fork (slice 3 layer B): the off-peak run all these notices came from (they share one stamp), if any.
        off_peak: Option<String>,
    },
    /// 到期的定时任务：prompt 原文作为 meta user 消息（docs/specs/rust-cli/tools-more.md §10.4）。
    Cron(rust_cli_kernel_api::cron::CronFire),
    /// 排队的 bash 模式命令（tui-input.md §2.2）。
    Bash { command: CommandId, line: String },
    /// 带内容块的人类输入（粘贴的图片，tui-input.md §3.2）。
    Content {
        command: CommandId,
        content: Vec<ContentBlock>,
        /// Fork: the App input's intent (the text block is the typed text).
        intent: Option<Box<rust_cli_kernel_api::input_intent::InputIntent>>,
    },
    /// Fork: a queued manual compaction (`Command::SubmitWith` with `QueuedKind::Compact`), or a typed
    /// `/compact [instructions]` under [`crate::SessionDeps::typed_compact`].
    Compact {
        command: CommandId,
        instructions: Option<String>,
    },
    /// Fork (desktop App): a resumed goal's continuation (Node `goal-continuation`, model-only):
    /// `text` is the wrapped continuation prompt, a meta user message.
    GoalContinuation { text: String },
}

/// Node `parseCompactCommand` (`core/src/runtime/helpers/commands.ts`): `Some(instructions)` for a typed
/// `/compact [instructions]` (an empty rest is none), `None` for any other text.
fn parse_compact(text: &str) -> Option<Option<String>> {
    let trimmed = text.trim();
    if trimmed == "/compact" {
        return Some(None);
    }
    let rest = trimmed.strip_prefix("/compact ")?.trim();
    Some((!rest.is_empty()).then(|| rest.to_owned()))
}

impl Actor {
    /// Fork: under [`crate::SessionDeps::typed_compact`] a typed `/compact` text runs the manual compaction where
    /// Node parses it, at the turn start after queue admission (specs/fork-rust-agent-parity.md HK-UP-01 item 2).
    fn typed_compact(&self, input: TurnInput) -> TurnInput {
        if !self.deps.typed_compact {
            return input;
        }
        match input {
            // A batch with later inputs (only without `one_input_per_turn`) stays a model turn.
            TurnInput::Human {
                command,
                text,
                more,
                ..
            } if more.is_empty()
                && let Some(instructions) = parse_compact(&text) =>
            {
                TurnInput::Compact {
                    command,
                    instructions,
                }
            }
            input => input,
        }
    }

    pub(crate) async fn start_turn(&mut self, input: TurnInput) -> Result<(), StoreError> {
        self.start_turn_with(input, Default::default()).await
    }

    /// Fork: [`Self::start_turn`] with the limits of the input that opens the turn (automation id, hidden tools,
    /// specs/fork-rust-automations.md). Only a human input's turn takes them; Bash, a compaction, a goal continuation, a
    /// cron fire and notices run without, so no other turn can inherit an input's limits.
    pub(crate) async fn start_turn_with(
        &mut self,
        input: TurnInput,
        limits: rust_cli_kernel_api::turn_limits::TurnLimits,
    ) -> Result<(), StoreError> {
        let input = self.typed_compact(input);
        self.drop_ended_off_peak_baseline();
        // The held SessionStart result is written first: Node's `session_persistence` phase runs before the
        // turn's `TurnStarted`, the UserPromptSubmit hook and the input. Bash and compaction are not turns in Node
        // (`turn.ts` returns before that phase for `/compact`), so they do not write it.
        // Fork (slice 5): `/dream` returns before that phase as well (`turn.ts` runs its branch first), so a held result waits for
        // the next real input.
        // Both input shapes carry the command, as `start_human_turn` reads it (the text blocks, joined).
        let dream = match &input {
            TurnInput::Human { text, .. } => crate::dream::command(text).is_some(),
            TurnInput::Content { content, .. } => {
                let text = content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                crate::dream::command(&text).is_some()
            }
            _ => false,
        };
        if !dream && !matches!(input, TurnInput::Bash { .. } | TurnInput::Compact { .. }) {
            self.commit_pending_session_start().await?;
        }
        // Fork (slice 3 layer B): a human input that opens an off-peak run's turn. The commands that exist when it launches are
        // not the run's (`off_peak_shells.rs`).
        if let Some(execution) = limits.off_peak_execution() {
            self.open_off_peak_baseline(execution).await;
        }
        let mut notice_run = None;
        let meta = |source: &str| UserOrigin::Meta {
            source: source.to_owned(),
        };
        // 定时任务触发：界面行与 `/loop` 的折叠说明（排在 prompt 之前，tools-more.md §18.3）。
        let mut fired = None;
        let (texts, notices) = match input {
            // 人类输入先跑 UserPromptSubmit（hooks.rs），输入在回合任务里提交。
            TurnInput::Human {
                command,
                text,
                screened,
                more,
                intent,
            } => {
                let content = if text.is_empty() && intent.is_some() {
                    // Quotes alone are an input (Node `session-flow.ts`); the block becomes its text.
                    Vec::new()
                } else {
                    vec![ContentBlock::Text { text }]
                };
                self.start_human_turn(command, content, (screened, more), intent, limits);
                return Ok(());
            }
            TurnInput::Content {
                command,
                content,
                intent,
            } => {
                self.start_human_turn(command, content, (None, Vec::new()), intent, limits);
                return Ok(());
            }
            TurnInput::Bash { command, line } => {
                self.start_bash_turn(command, line);
                return Ok(());
            }
            TurnInput::Compact {
                command,
                instructions,
            } => {
                if let Err(reason) = self.start_compaction(command, instructions) {
                    tracing::warn!(%reason, "queued compaction could not start");
                }
                return Ok(());
            }
            TurnInput::GoalContinuation { text } => (
                vec![(text, meta(rust_cli_kernel_api::goal::CONTINUATION_SOURCE))],
                Vec::new(),
            ),
            TurnInput::Cron(fire) => {
                fired = Some(self.fire_prelude(fire.kind));
                // `/loop` 的哨兵在这里展开（tools-more.md §17.3）。
                let prompt = self.resolve_loop_prompt(fire.prompt).await;
                (vec![(prompt, meta(crate::cron::CRON_SOURCE))], Vec::new())
            }
            TurnInput::Notices {
                mut notices,
                off_peak,
            } => {
                notice_run = off_peak;
                // Node `orderTaskNotificationsForParsing`: the batch's terminal notices come first.
                crate::lane::order_for_parsing(&mut notices);
                // 同伴消息开回合时用空闲的写法与自己的来源（cross-session.md §1.7）。
                let texts = notices
                    .iter()
                    .map(|notice| (notice.turn_text(), meta(notice.source())))
                    .collect();
                (texts, notices)
            }
        };
        // Fork: the Node desktop agent stores a batch of task notifications as one user message with a
        // text block per notification (`persistBackgroundTaskNotificationBatch`); the model request is
        // the same either way. Mixed sources (a peer message among them) keep a message each.
        // The run of each stall reminder, index-aligned with the notices (None for every other notice).
        let stalls: Vec<Option<String>> = notices
            .iter()
            .map(|notice| match notice {
                Waiting::Stall(stall) => {
                    (!stall.execution_id.is_empty()).then(|| stall.execution_id.clone())
                }
                _ => None,
            })
            .collect();
        // Fork (9.51, W8d): the origin fragment of each workflow run notice, index-aligned the same way.
        let workflows: Vec<Option<serde_json::Value>> = notices
            .iter()
            .map(|notice| match notice {
                Waiting::WorkflowNotice { workflow, .. } => workflow.clone(),
                // Fork (slice 5): a dream's origin meta travels whole in the same slot (`origin_meta_for` takes it).
                Waiting::DreamNotice { origin, .. } => Some(origin.clone()),
                _ => None,
            })
            .collect();
        let blocks: Vec<NoticeBlock> = if self.deps.one_input_per_turn
            && texts.len() > 1
            && texts.iter().all(|(_, origin)| {
                matches!(origin, UserOrigin::Meta { source } if source == crate::notices::NOTICE_SOURCE)
            }) {
            let origin = texts[0].1.clone();
            let content = texts
                .into_iter()
                .map(|(text, _)| ContentBlock::Text { text })
                .collect();
            // One block for the whole batch: its execution only when the batch is exactly one stall reminder.
            let execution = if stalls.len() == 1 { stalls[0].clone() } else { None };
            // A batch keeps the base meta only (Node `batch_meta`), so no workflow payload.
            vec![NoticeBlock {
                content,
                origin,
                stall_execution: execution,
                workflow_meta: None,
            }]
        } else {
            texts
                .into_iter()
                .enumerate()
                .map(|(index, (text, origin))| {
                    NoticeBlock {
                        content: vec![ContentBlock::Text { text }],
                        origin,
                        stall_execution: stalls.get(index).cloned().flatten(),
                        workflow_meta: workflows.get(index).cloned().flatten(),
                    }
                })
                .collect()
        };
        let before = fired
            .as_ref()
            .map(|fired| fired.before.clone())
            .unwrap_or_default();
        let users: Vec<Message> = before
            .into_iter()
            .chain(blocks.into_iter().map(|block| {
                Message::User(UserMessage {
                    stall_execution: block.stall_execution,
                    workflow_meta: block.workflow_meta,
                    epilogue_start: None,
                    intent: None,
                    id: self.deps.ids.message(),
                    content: block.content,
                    origin: block.origin,
                })
            }))
            .collect();
        // 一个事务：几条通知一起成立；折叠说明与定时任务的 prompt 一起成立；同伴项“已并入”的事实与它们的 user 消息
        // 一起成立（cross-session.md §2.4，F139）。checkpoint 挂在这次运行最后一条 user 消息上（drive 的同一规则）。
        let prompt = users.last().map(|message| message.id().clone());
        let merged = notices.iter().flat_map(Waiting::merged_facts).collect();
        let appended = self.append(None, users, merged).await?;
        if let (Some(fired), Some(prompt)) = (fired, &prompt) {
            self.fired(fired, prompt.clone());
        }
        // 通知已经在对话里：现在才 ack（至少一次）。
        for notice in &notices {
            self.ack_notice(notice).await;
        }
        let turn = self.deps.ids.turn();
        // Cron fires and notices never carry an input's limits (see `start_turn_with`): their turn gets the defaults by
        // construction here, not by the caller's `limits` argument. The exception is a notification turn whose notices
        // came from an off-peak run's work (Node `prepareOffPeakTurn`, `ownsTurn`): it is bound to the run's model and
        // ticket in one step, before `TurnStarted`, so the run counts the turn as its own from its first event.
        let mut limits = rust_cli_kernel_api::turn_limits::TurnLimits::default();
        let mut ticket = None;
        if let (Some(execution), Some(port)) = (notice_run.as_deref(), &self.deps.off_peak)
            && let Some(binding) = port.bind_notice_turn(&self.meta.id, &turn, execution)
        {
            limits = limits.with_off_peak_run(Some(execution), binding.selection);
            ticket = Some(binding.ticket);
            self.open_off_peak_baseline(execution).await;
        }
        // 先开始回合，再发这些消息（与人类输入的回合同一个顺序）。
        self.log.append(KernelEvent::TurnStarted {
            turn: turn.clone(),
            command: None,
        });
        self.after_commit(appended).await;
        let (opening, mut request) = self.open_main_turn(turn, &limits);
        request.off_peak_ticket = ticket;
        let runner = self.deps.runner.clone();
        let sink = opening.sink.clone();
        let signal = opening.abort.clone();
        let task = self.deps.spawner.spawn("query-run", async move {
            runner.run(request, sink, signal).await
        });
        self.launch(opening, task, prompt, None, limits);
        Ok(())
    }

    pub(crate) async fn on_sink(&mut self, request: SinkRequest) {
        match request {
            SinkRequest::Message { message, reply } => {
                let _ = reply.send(self.record(vec![message], Vec::new()).await);
            }
            SinkRequest::Event(event) => self.forward(event),
            SinkRequest::ArmMonitor {
                monitor,
                events,
                reply,
            } => {
                let _ = reply.send(self.arm_monitor(monitor, events));
            }
            SinkRequest::Ask { request, reply } => {
                self.ask(request, reply, crate::actor::AskScope::Turn);
            }
            SinkRequest::CancelAsk { tool_use } => self.cancel_ask(&tool_use),
            SinkRequest::ClaimSteering {
                prompts_only,
                reply,
            } => {
                self.prune_stalls().await;
                let _ = reply.send(self.claim_steering(prompts_only));
            }
            SinkRequest::SettleSteering {
                fates,
                notices,
                reply,
            } => {
                let settled = self.settle_steering(fates, notices).await;
                let _ = reply.send(settled);
            }
            SinkRequest::Metered {
                message,
                metered,
                reply,
            } => {
                self.note_request(&metered);
                let speed = match metered.as_ref() {
                    Metered::Model(call) => output_speed(call),
                    Metered::Tool(_) => None,
                };
                // 没有消息的计量（没有内容的失败请求、丢弃的响应）单独一批。
                let messages = message.into_iter().collect();
                // Only a call that will be announced is carried past the commit (`announce_completed` drops the others).
                let completed = match metered.as_ref() {
                    Metered::Model(call) if call.status == CallStatus::Completed => {
                        Some(call.clone())
                    }
                    _ => None,
                };
                let result = self.record(messages, vec![Fact::from(*metered)]).await;
                // 先落库，再记下并发出（只在内存，F105）。
                if let (Ok(()), Some(speed)) = (&result, speed) {
                    self.output_speed = Some(speed);
                    self.log.append(KernelEvent::OutputSpeed { speed });
                }
                if let (Ok(()), Some(call)) = (&result, completed) {
                    self.announce_completed(call);
                }
                let _ = reply.send(result);
            }
            SinkRequest::Messages { messages, reply } => {
                let _ = reply.send(self.record(messages, Vec::new()).await);
            }
            SinkRequest::Compaction {
                messages,
                session_start_context,
                reply,
            } => {
                // A compaction whose SessionStart run gave a context replaces the held result, once the batch has
                // committed (Node `discardPendingSessionStartContext` after `compactSessionStart.hasContext`).
                let result = self.record(messages, Vec::new()).await;
                if session_start_context && result.is_ok() {
                    self.pending_session_start.clear();
                }
                let _ = reply.send(result);
            }
            SinkRequest::CompactStarted(trigger) => crate::compact::compact_started(self, trigger),
            SinkRequest::CompactFailed(trigger, message) => {
                self.log
                    .append(KernelEvent::CompactFailed { trigger, message });
            }
            SinkRequest::CompactSkipped(trigger) => {
                self.log.append(KernelEvent::CompactSkipped { trigger });
            }
            SinkRequest::SetPlan {
                enabled,
                tool_call,
                reply,
            } => {
                let changed = self.change_plan(enabled, tool_call).await;
                let _ = reply.send(changed.map_err(failed));
            }
            SinkRequest::View { reply } => {
                let _ = reply.send(self.run_view());
            }
            SinkRequest::Title(title) => self.retitle(title).await,
            SinkRequest::ExternalTitle(title) => self.external_title(title).await,
            SinkRequest::SetWorkspace { root, reply } => {
                let _ = reply.send(self.change_workspace(root).await);
            }
            SinkRequest::Conversation { reply } => {
                let _ = reply.send(self.messages.clone());
            }
            SinkRequest::GoalChecked {
                condition,
                verdict,
                reply,
            } => {
                let _ = reply.send(self.goal_checked(condition, verdict).await);
            }
        }
    }

    /// 会话现在的状态（[`SinkRequest::View`]）：判决用的模式（plan 开时是 plan）、计划模式的会话标志、工作目录、主模型与
    /// 目标，同一时刻的值。
    pub(crate) fn run_view(&self) -> RunView {
        RunView {
            base_mode: self.execution.mode,
            plan_flags: self.plan_flags,
            selection: Some(self.selection.clone()),
            // Fork (desktop App): the desktop goal is verified after the turn (goal_verify.rs), not by the stop hook.
            goal: self.goal.condition().filter(|_| !self.deps.desktop_goals),
            execution_worktree: self.execution_worktree.clone(),
            turn: self
                .running
                .as_ref()
                .map(|running| running.limits.clone())
                .unwrap_or_default(),
            turn_id: self.running.as_ref().map(|running| running.turn.clone()),
            ..RunView::new(self.mode(), self.meta.workspace.clone())
        }
    }

    fn failure(&self) -> Option<StoreError> {
        self.running
            .as_ref()
            .and_then(|running| running.failure.clone())
    }

    /// 提交失败：记下原因并中止本回合，之后的提交一律拒绝。主循环拿到的是存储原样的错误。
    ///
    /// 工作线 F77：记一条 warn。以前原因只进回合的结局（界面上的 `storage error: …`），日志里没有一行。
    fn fail(&mut self, error: StoreError) -> StoreError {
        if let Some(running) = &mut self.running {
            running.abort.abort(AbortReason::User);
            running.failure.get_or_insert_with(|| error.clone());
        }
        tracing::warn!(event = "session.write.failed", session = %self.meta.id, reason = %error, "a turn write could not be stored; the turn stops");
        error
    }

    /// 主循环交来的消息（一条、一组或没有）与计量：一个事务（[`Self::append`]），成功后进历史（[`Self::after_commit`]）；
    /// 失败时中止本回合（[`Self::fail`]），之后的提交一律拒绝。批次带上本回合开头那条输入的命令（`command_of`）。
    ///
    /// 工作线 F130：以前一条消息、一组消息（压缩的结果、目标的判定）与只有计量各走一条路径，一组消息那条内联了失败处理、
    /// 少了 warn 日志。
    pub(crate) async fn record(
        &mut self,
        messages: Vec<Message>,
        usage: Vec<Fact>,
    ) -> Result<(), StoreError> {
        if let Some(error) = self.failure() {
            return Err(error);
        }
        let command = messages
            .iter()
            .find_map(|message| self.command_of(message.id()));
        // Fork: a launch result that no tool result follows in the round holds its command's notice back from the request after it.
        if let Some(running) = self.running.as_mut() {
            note_launches(&mut running.launched, &messages);
        }
        match self.append(command, messages, usage).await {
            Ok(appended) => {
                self.after_commit(appended).await;
                Ok(())
            }
            Err(error) => Err(self.fail(error)),
        }
    }

    fn forward(&mut self, event: QueryEvent) {
        let Some(running) = self.running.as_ref() else {
            return;
        };
        let (turn, prompt) = (running.turn.clone(), running.prompt.clone());
        if matches!(event, QueryEvent::PromptBlocked { .. })
            && let Some(running) = self.running.as_mut()
        {
            running.prompt_blocked = true;
        }
        if let QueryEvent::ToolFinished { tool_use, output } = &event {
            self.ledger.tool_finished(tool_use, output);
        }
        // Fork: keep the dispatch for the cold projection (HK-UP-01 Design 4): anchored to the turn's user message,
        // bounded like the event log retention; the view drops a record whose anchor is not stored any more. A
        // dispatch of a turn without a stored prompt (the compact turn) is live-only, like a blocked prompt's.
        if let (Some(prompt), QueryEvent::HookInvocation { invocation }) = (prompt, &event) {
            self.keep_hook_invocation(Some(prompt), invocation.clone());
        }
        self.log.append(kernel_event(turn, event));
    }

    /// Fork: keep a dispatch for the cold projection (HK-UP-01 Design 4), bounded like the event log retention. A
    /// dispatch without a turn (a SessionStart dispatch, recorded by `finish_startup`) waits with no anchor until the
    /// next human turn takes it (input.rs).
    pub(crate) fn keep_hook_invocation(
        &mut self,
        anchor_message: Option<rust_cli_kernel_api::ids::MessageId>,
        invocation: rust_cli_kernel_api::hooks::HookInvocation,
    ) {
        if self.hook_invocations.len() >= crate::log::RETAIN as usize {
            self.hook_invocations.remove(0);
        }
        self.hook_invocations
            .push(rust_cli_kernel_api::hooks::HookInvocationRecord {
                anchor_message,
                invocation,
            });
    }

    /// `requests` is the actor's request channel: the end-of-turn capture serves it while it runs (see
    /// `browser_turn_screenshot`), and the requests it keeps are pushed to `deferred` in arrival order.
    pub(crate) async fn finish_turn(
        &mut self,
        requests: &mut mpsc::Receiver<Request>,
        deferred: &mut Vec<Request>,
    ) {
        let Some(running) = self.running.take() else {
            return;
        };
        self.cancel_turn_asks();
        // Fork (D2): Node's capture runs under the turn's abort signal; the same token reaches the capture here.
        let abort = running.abort.token().clone();
        let result = running.task.await;
        // Fork (slice 3 layer B): what an off-peak turn started is the run's work from here on.
        self.close_off_peak_baseline().await;
        // Fork (D2): the turn's browser candidate is consumed here, once, whatever the outcome (no stale candidate). The
        // tool side keys it by the run (`ToolUseContext::run`), the turn's run; a compaction turn has none.
        let candidate = running.run.as_ref().and_then(|run| {
            rust_cli_kernel_api::browser_turn::take(self.meta.id.as_str(), run.as_str())
        });
        let outcome = match (running.failure, result) {
            (Some(error), _) => TurnOutcome::Failed {
                message: error.to_string(),
                code: None,
                provider: None,
            },
            (None, Ok(Ok(QueryStop::Completed))) => TurnOutcome::Success,
            (None, Ok(Ok(QueryStop::Aborted))) => TurnOutcome::Interrupted,
            (None, Ok(Ok(QueryStop::HookStopped))) => TurnOutcome::HookStopped,
            (None, Ok(Ok(QueryStop::StopHookPrevented))) => TurnOutcome::StopHookPrevented,
            (None, Ok(Ok(QueryStop::MaxTurns))) => TurnOutcome::Failed {
                message: "reached the maximum number of turns".to_owned(),
                code: None,
                provider: None,
            },
            (None, Ok(Ok(QueryStop::Blocked { message }))) => TurnOutcome::Failed {
                message,
                code: None,
                provider: None,
            },
            // Node `lastError.code` is the provider code when the error has one (error-payload.ts `selectErrorCode`).
            (None, Ok(Ok(QueryStop::ApiError { message, provider }))) => TurnOutcome::Failed {
                message,
                code: provider.as_ref().map(|provider| provider.code.clone()),
                provider,
            },
            (None, Ok(Err(error))) => TurnOutcome::Failed {
                message: error.to_string(),
                code: error
                    .provider()
                    .map(|provider| provider.code.clone())
                    .or_else(|| error.code().map(str::to_owned)),
                provider: error.provider().cloned().map(Box::new),
            },
            (None, Err(error)) => TurnOutcome::Failed {
                message: error.to_string(),
                code: None,
                provider: None,
            },
        };
        // Node `turn_usage`（usage.md §2.4）：只在这次运行的输入已经落库时写；压缩运行没有输入。用量行是观测，
        // 写不进去只记日志，不改回合的结果。
        let prompted = running
            .prompt
            .as_ref()
            .is_some_and(|prompt| self.messages.iter().rev().any(|m| m.id() == prompt));
        if prompted {
            let status = match &outcome {
                TurnOutcome::Success
                | TurnOutcome::HookStopped
                | TurnOutcome::StopHookPrevented => CallStatus::Completed,
                TurnOutcome::Interrupted => CallStatus::Cancelled,
                TurnOutcome::Failed { .. } => CallStatus::Error,
            };
            if let Err(reason) = self.commit(None, vec![Fact::TurnEnded { status }]).await {
                tracing::warn!(%reason, "the turn usage could not be stored");
            }
        }
        let usage = self
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::Assistant(assistant) => assistant.usage,
                _ => None,
            });
        // 回合结束那一行（修复线 F118，tui-display.md §2.7）：排在 TurnFinished 之后、下一个回合之前。
        let interrupted = matches!(outcome, TurnOutcome::Interrupted);
        let completed = matches!(
            outcome,
            TurnOutcome::Success | TurnOutcome::HookStopped | TurnOutcome::StopHookPrevented
        );
        let failed = matches!(outcome, TurnOutcome::Failed { .. });
        // Fork (specs/fork-rust-automations.md "Session title of a run"): the title this completed turn enqueues is bound
        // to its off-peak run before `TurnFinished` below, where the Host releases the turn's own round.
        if completed && let Some(execution) = running.limits.off_peak_execution() {
            self.bind_title_to_run(execution);
        }
        // Fork (project memory, slice 4): only a turn that ended in success feeds the extraction (Node schedules at the turn's
        // completion, not after an interrupt, a failure or a hook stop).
        // Node completes a turn whose Stop hook prevented continuation as a success and schedules after it; only a prompt a
        // hook blocked returns before the loop (`turn.ts`), and that turn has no model reply to learn from.
        let succeeded = matches!(
            outcome,
            TurnOutcome::Success | TurnOutcome::StopHookPrevented
        ) && running.prompt.as_ref().is_none_or(|prompt| {
            self.messages
                .iter()
                .skip_while(|message| message.id() != prompt)
                .skip(1)
                .any(|message| matches!(message, Message::Assistant(_)))
        });
        // Node gates on the turn's driver (an external agent's turn is known by the model it started with) and extracts with the
        // loop's final model, which a takeover changes.
        let external = running.selection.external_agent().is_some();
        let selection = running
            .taken_over
            .get()
            .unwrap_or_else(|| running.selection.clone());
        // A compaction turn has no run (`start_compaction`); only main-loop turns pause the queue.
        let main_loop = running.run.is_some();
        let running_run = running.run.clone();
        let turn = running.turn.clone();
        let anchor_turn = running.turn.clone();
        let prompt_blocked = running.prompt_blocked;
        // Fork (D2): Node's appendBrowserTurnScreenshot runs after the loop completed and before TurnComplete, and
        // turnEnded follows the turn. Only a successful turn with a prompt gets the screenshot; the row goes before
        // TurnFinished so the protocol sink sends helper/turn/ended after it.
        let shot = if matches!(outcome, TurnOutcome::Success) {
            self.browser_turn_screenshot(
                &turn,
                running.prompt.as_ref(),
                candidate,
                abort,
                requests,
                deferred,
            )
            .await
        } else {
            None
        };
        if let Some(event) = shot {
            self.log.append(event);
        }
        self.log.append(KernelEvent::TurnFinished {
            turn: running.turn,
            outcome,
            usage,
        });
        self.turn_duration(turn, running.timing, interrupted).await;
        // Fork (slice 5): the `/dream` command is not a conversation turn Node extracts from; its run starts here when the turn
        // completed (Node registers it before the reply).
        let dream = self.dreams.handoff.take();
        if let Some(handoff) = &dream {
            self.finish_dream_turn(handoff.clone(), completed).await;
        }
        if succeeded && main_loop && !external && dream.is_none() {
            self.schedule_extraction(running_run, selection).await;
        }
        self.goal_touched = true;
        self.after_turn(completed);
        if interrupted {
            self.pause_goal_after_cancel().await;
        }
        // Fork: Node core pauses the queue on a turn error (`queueAutoDrain = false`), so the waiting inputs stay
        // queued until the user continues (`setAutoDrain`); the projection shows `pauseReason: "error"`.
        if failed
            && main_loop
            && self.deps.error_holds_queue
            && self.inbox.has_inputs()
            && self.inbox.set_held(true)
        {
            self.emit_queue();
        }
        // The `/goal X` control turn: its continuation is the first, unverified one (Node `verifyBeforeFirstContinue`).
        let control = self.goal.continue_after_set;
        if self.continue_goal_after_set(completed).await {
            return;
        }
        // Node's desktop prompt (`admitPrompt`) runs no post-turn goal loop, so a blocked prompt is not verified.
        if !control
            && completed
            && !prompt_blocked
            && self.verify_goal_after_turn(anchor_turn).await
        {
            return;
        }
        self.start_next().await;
    }

    /// 空闲时开下一个回合：先 next 通道（插话与后台通知，到达顺序），再 `Queue` 输入（优先级 `later`），
    /// 最后是到期的定时任务（lane.rs）。
    pub(crate) async fn start_next(&mut self) {
        // 关闭中（R1-1）：排队的输入、通知与定时任务都不再开回合；通知没有 ack，会话再打开时送达。进程要退出
        // （`Shutdown`，修复线 F38）时同样。
        if self.closing.is_some() || self.shutting_down {
            return;
        }
        // Fork: a promoted input holds the foreground (`Command::ReserveForeground`); it starts its own turn.
        if self.inbox.reserved() {
            return;
        }
        // 这次工作期间到达的本地命令记录先进对话，再开下一个回合（修复线 L-A，tui-manage.md §11.3）。
        self.flush_held_records().await;
        self.prune_stalls().await;
        let (input, execution) = if let Some(next) = self.next_turn_input() {
            next
        } else if let Some(fire) = self.next_cron().await {
            (TurnInput::Cron(fire), None)
        } else {
            return;
        };
        // Fork: the item's turn limits (automation id, hidden tools) belong to the turn it opens.
        let limits = execution
            .as_ref()
            .map(|execution| execution.limits.clone())
            .unwrap_or_default();
        // Fork: the item's frozen state becomes the session's through the same facts as `SetModel` /
        // `SetMode` / `SetPlan`, so a cold open sees what the turn ran with.
        if let Some(execution) = execution
            // Boxed: the mode change's peer release is an async path back into `start_next` (not taken
            // here, `submitted_execution` does not start peers, but the future type is recursive).
            && let Err(reason) = Box::pin(self.submitted_execution(execution)).await
        {
            tracing::warn!(%reason, "queued input's execution state could not be applied");
        }
        // 提交失败时只记日志：排队输入已出队，前端从 QueueChanged 看到它消失；通知没有 ack，
        // 会再次送达。
        let started = self.start_turn_with(input, limits).await;
        if let Err(reason) = started {
            tracing::warn!(%reason, "queued input could not start a turn");
        }
    }
}

#[path = "turn_interact.rs"]
mod interact;

/// The log event of a query event in `turn` (the actor's own run and a mirrored child run, crate::child_live).
pub(crate) fn kernel_event(
    turn: rust_cli_kernel_api::ids::TurnId,
    event: QueryEvent,
) -> KernelEvent {
    event.into_kernel_event(turn)
}

#[cfg(test)]
#[path = "write_failure_tests.rs"]
mod write_failure_tests;

#[cfg(test)]
#[path = "error_hold_tests.rs"]
mod error_hold_tests;
