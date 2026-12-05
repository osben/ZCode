//! 人类输入开的回合（docs/specs/rust-cli/session-lifecycle.md §3.1 的时序）：斜杠命令展开 → `@` 提及 →
//! UserPromptSubmit → 提交输入 → 主循环，都在回合任务里，actor 照常处理中断与 `view`（工作线 F130 从 hooks.rs 移来：
//! hooks.rs 只留 hook 事件的组装与会话侧的 hook）。

use std::sync::Arc;

use rust_cli_kernel_api::abort::AbortReason;
use rust_cli_kernel_api::hooks::{HookEventName, HookOutcome};
use rust_cli_kernel_api::ids::{CommandId, MessageId};
use rust_cli_kernel_api::message::{
    AttachmentMessage, ContentBlock, Message, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::orchestration::{QueryEvent, QueryStop, RunSink};
use rust_cli_kernel_api::session_api::KernelEvent;

use crate::actor::Actor;

impl Actor {
    /// 人类输入开的回合：UserPromptSubmit → 提交输入 → 主循环（当步 attachment 之后提交 hook 消息），都在回合
    /// 任务里（spec §3.1 的时序图）。`screened` 是插话在并入点已跑过的结果，有值时不再跑 hook。`content` 是输入的
    /// 内容块（文字，加粘贴的图片，tui-input.md §3.2）；UPS 与 `@` 提及只看文字块。
    ///
    /// `more` 是成批进这个回合的后续输入（修复线 L-A，query.md §4.3）：第一条之后按顺序各提交一条人类消息，它们在
    /// 工具边界筛查过的 hook 消息随第一条的一起交给主循环。
    pub(crate) fn start_human_turn(
        &mut self,
        command: CommandId,
        content: Vec<ContentBlock>,
        (screened, more): (Option<Box<HookOutcome>>, Vec<crate::turn::MorePrompt>),
        intent: Option<Box<rust_cli_kernel_api::input_intent::InputIntent>>,
        limits: rust_cli_kernel_api::turn_limits::TurnLimits,
    ) {
        let prompt = self.deps.ids.message();
        let text = content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let summary = crate::hooks::attachments_summary(&content);
        let user = Message::User(UserMessage {
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
            intent: None,
            id: prompt.clone(),
            content,
            origin: UserOrigin::Human,
        });
        let turn = self.deps.ids.turn();
        // `/goal` 是内置的本地命令：消息按 actor 现在的目标算好，不经 skill 展开（goal.md §2.1）。
        let goal = crate::goal::command(&text).map(|args| self.goal_inputs(args, prompt.clone()));
        // Fork (slice 5): `/dream` is a command turn of its own. Its task asks the port to admit the launch and hands the slot over;
        // the actor starts the run when the turn completes (`finish_dream_turn`). An external agent's model offers none.
        let dream = goal
            .is_none()
            .then(|| crate::dream::command(&text))
            .flatten()
            .map(|command| {
                let handoff = Arc::new(crate::dream::Handoff::default());
                self.dreams.handoff = Some(handoff.clone());
                (
                    command,
                    handoff,
                    self.deps.memory_agents.clone(),
                    self.dreams.pending(),
                )
            });
        self.log.append(KernelEvent::TurnStarted {
            turn: turn.clone(),
            command: Some(command.clone()),
        });
        if self.deps.desktop_goals && goal.as_ref().is_some_and(|inputs| !inputs.query) {
            self.log
                .append(KernelEvent::TurnControlOnly { turn: turn.clone() });
        }
        // Fork: the SessionStart dispatches that waited for this turn report their rows now (HK-UP-01, Node's pending
        // SessionStart rows): after the turn's header and before its input, like Node's flush on the next user-intent
        // TurnStarted. Their records anchor to this turn's prompt, so the view keeps them with it. Only a SessionStart
        // dispatch waits (finish_startup records it); every dispatched event already landed in its own turn.
        for record in &mut self.hook_invocations {
            if record.anchor_message.is_none()
                && record.invocation.hook_event == HookEventName::SessionStart
            {
                record.anchor_message = Some(prompt.clone());
                self.log.append(KernelEvent::HookInvocation {
                    turn: turn.clone(),
                    invocation: record.invocation.clone(),
                });
            }
        }
        let hook = self.user_prompt_submit(&text, Some(turn.clone()), summary);
        // Fork: the share context this input attaches (Node `turn.ts`): read from the intent before it moves.
        let shared_context = intent.as_deref().and_then(shared_context_ref);
        let session_id = self.meta.id.clone();
        let store = self.deps.store.clone();
        let (opening, request) = self.open_main_turn(turn, &limits);
        let hooks = self.deps.hooks.clone();
        let runner = self.deps.runner.clone();
        let commands = self.deps.commands.clone();
        let ids = self.deps.ids.clone();
        let sink = opening.sink.clone();
        let context = self.command_context(&request.run, &opening.abort, sink.clone());
        let mention_context = self.command_context(&request.run, &opening.abort, sink.clone());
        let user_inputs = self.deps.inputs.clone();
        let signal = opening.abort.clone();
        let input_id = prompt.clone();
        let hook_rows = self.deps.hook_rows;
        let task = self.deps.spawner.spawn("query-run", async move {
            // 斜杠命令先展开（UPS 在展开之后，ext.md §2.7）；不是命令时就是这条输入本身。
            // Fork (slice 5): the reply of `/dream`, shown as the turn's assistant row and kept out of the conversation.
            let mut display: Option<Message> = None;
            let mut inputs = match (goal, dream) {
                (Some(inputs), _) => inputs,
                (None, Some((command, handoff, agents, running_here))) => {
                    // Node `externalAgentTurnRefusal`: an ACP agent runs only interactive chat turns, so `/dream` (with or without
                    // arguments, memory on or off) fails the turn before anything else (`turn.ts`).
                    if let Some(agent) = request.selection.external_agent() {
                        return Ok(QueryStop::ApiError {
                            message: format!(
                                "ACP agent {agent} runs only interactive chat turns; /dream need a ZCode model. Switch the model to continue."
                            ),
                            provider: None,
                        });
                    }
                    let found = crate::dream::inputs(
                        agents,
                        command,
                        &request.session,
                        running_here,
                        ids.as_ref(),
                        (
                            request.messages.clone(),
                            request.selection.clone(),
                            request.run.clone(),
                        ),
                        &handoff,
                    )
                    .await;
                    match found {
                        Ok((inputs, reply)) => {
                            // Node `throwIfTurnAborted` after the launch (`dream.ts:82`): an interrupt that landed while the
                            // admission ran ends the turn here, and the turn's end gives the slot back.
                            if signal.token().is_cancelled() {
                                return Ok(QueryStop::Aborted);
                            }
                            display = Some(reply);
                            inputs
                        }
                        Err(message) => return Ok(QueryStop::Blocked { message }),
                    }
                }
                (None, None) => {
                    crate::slash::expand(commands.as_ref(), ids.as_ref(), user, context).await
                }
            };
            // Fork: the quotes join the input after slash expansion (Node composes `expandedInput`, `turn.ts`), so the
            // command, its arguments, the mentions and the UserPromptSubmit hook read the typed text only.
            if let Some(intent) = intent {
                attach_intent(&mut inputs.messages, &input_id, intent);
            }
            // Fork: the context goes into the history once, before the input (Node adds it unless a `shared_context`
            // message is already in the history). Its row is stored already, so the store does not write it again.
            if let Some(context) = shared_context {
                let present = request.messages.iter().any(|message| {
                    matches!(message, Message::User(user)
                        if matches!(&user.origin, UserOrigin::Meta { source }
                            if source == rust_cli_kernel_api::shared_context::SOURCE))
                });
                if !present {
                    // Node `turn.ts` throws when the text is missing or unreadable: the turn fails before the input
                    // is stored or the model is called.
                    let found = match store.shared_context(&session_id, &context).await {
                        Ok(Some(found)) if !found.text.trim().is_empty() => found,
                        other => {
                            tracing::warn!(
                                event = "session.shared_context.unavailable",
                                session = %session_id,
                                found = other.as_ref().is_ok_and(Option::is_some),
                                "the shared context text is not available for the turn"
                            );
                            return Ok(QueryStop::Blocked {
                                message: "shared context content is unavailable".to_owned(),
                            });
                        }
                    };
                    inputs.messages.insert(
                        0,
                        Message::User(UserMessage {
                            stall_execution: None,
                            workflow_meta: None,
                            epilogue_start: None,
                            intent: None,
                            id: found.message,
                            content: vec![ContentBlock::Text {
                                text: found.text.trim().to_owned(),
                            }],
                            origin: UserOrigin::Meta {
                                source: rust_cli_kernel_api::shared_context::SOURCE.to_owned(),
                            },
                        }),
                    );
                }
            }
            // 普通输入的 `@` 提及（在 UPS 之前）：attachment 排在输入之后提交
            // （docs/specs/rust-cli/tui-input.md §1.1）。
            if inputs.plain && inputs.query {
                let mentioned = user_inputs.mentions(&text, mention_context).await;
                inputs
                    .messages
                    .extend(mentioned.into_iter().map(|attachment| {
                        Message::Attachment(AttachmentMessage {
                            id: ids.message(),
                            source: attachment.source,
                            text: attachment.text,
                            data: attachment.data,
                        })
                    }));
            }
            // 修 bug（F37）：以前展开之后、hook 之后各看一次中止，已中止就返回 `Aborted`、什么都不提交，空档里按 esc、
            // 收到退出信号或关闭时用户刚发的输入没了。处理输入之后不看中止（session-lifecycle.md §3.1）：输入照常
            // 提交，主循环在发请求之前看到中止、写中断标记（query.md §1.2）。阻塞与停止仍按 hook 的结果。
            // 退出（`Shutdown`，修复线 F38）不同：收到退出信号不中止、直接退出，这条输入还没进对话，所以什么都不写。
            let shutdown = || signal.reason() == Some(AbortReason::Shutdown);
            if shutdown() {
                return Ok(QueryStop::Aborted);
            }
            // 不调模型的本地结果（`user-invocable: false`）：只提交，不跑 UPS。
            if !inputs.query {
                if let Some(message) = display {
                    sink.emit(QueryEvent::DisplayReply { message }).await;
                }
                for message in inputs.messages {
                    sink.commit_message(message).await?;
                }
                return Ok(QueryStop::Completed);
            }
            // 已中止时 hook 收到已取消的令牌，按取消收尾（结果里只有已完成的 hook 给出的）。
            let outcome = match screened {
                Some(outcome) => *outcome,
                None => hooks.run(hook, signal.token().clone()).await,
            };
            if shutdown() {
                return Ok(QueryStop::Aborted);
            }
            let invocation = hook_rows
                .then(|| crate::hooks::prompt_invocation(&outcome))
                .flatten();
            if outcome.blocking_error.is_some() {
                // Fork: Node shows the blocked input in its turn, reports the hook runs and completes the turn as a
                // success (`turn.ts`, specs/fork-rust-agent-parity.md HK-UP-01); the input is still not committed.
                if hook_rows {
                    let shown = inputs.messages.iter().find(|message| {
                        matches!(message, Message::User(user) if user.origin == UserOrigin::Human)
                    });
                    if let Some(message) = shown {
                        sink.emit(QueryEvent::PromptBlocked {
                            message: message.clone(),
                        })
                        .await;
                    }
                    if let Some(invocation) = invocation {
                        sink.emit(QueryEvent::HookInvocation { invocation }).await;
                    }
                    return Ok(QueryStop::Completed);
                }
                let message = outcome.notices.first().cloned().unwrap_or_default();
                return Ok(QueryStop::Blocked { message });
            }
            for message in &inputs.messages {
                sink.commit_message(message.clone()).await?;
            }
            if let Some(invocation) = invocation {
                sink.emit(QueryEvent::HookInvocation { invocation }).await;
            }
            let mut hook_messages = outcome.messages.clone();
            for extra in more {
                let text = match &extra.intent {
                    Some(intent) => intent.compose(&extra.text),
                    None => extra.text,
                };
                let message = Message::User(UserMessage {
                    stall_execution: None,
                    workflow_meta: None,
                    epilogue_start: None,
                    intent: extra.intent,
                    id: ids.message(),
                    content: vec![ContentBlock::Text { text }],
                    origin: UserOrigin::Human,
                });
                sink.commit_message(message.clone()).await?;
                inputs.messages.push(message);
                if let Some(screened) = extra.screened {
                    hook_messages.extend(screened.messages);
                }
            }
            if let Some(title) = outcome.session_title {
                sink.title(title).await;
            }
            if outcome.prevent_continuation {
                if !outcome.messages.is_empty() {
                    sink.commit_messages(outcome.messages.clone()).await?;
                }
                return Ok(QueryStop::Completed);
            }
            // 修 bug（F10）：以前 hook 消息在这里提交，排在当步 attachment（环境段等）之前；应先给输入
            // 产生当步 attachment，再追加 UPS 的结果。交给主循环在当步 attachment
            // 之后提交（query.md §1.1）。
            let mut request = request;
            request.messages.extend(inputs.messages);
            request.prompt_hook_messages = hook_messages;
            runner.run(request, sink, signal).await
        });
        self.launch(opening, task, Some(prompt), Some(command), limits);
    }

    /// 本回合开头那条 user 消息的提交带上命令 ID（Node `anchor.sourceCommandId`）。
    pub(crate) fn command_of(&self, message: &MessageId) -> Option<CommandId> {
        self.running
            .as_ref()
            .filter(|running| running.prompt.as_ref() == Some(message))
            .and_then(|running| running.command.clone())
    }
}

/// Fork: the context id of the first `shared_context_import` ref of an input's `sharedContextRefs`.
fn shared_context_ref(intent: &rust_cli_kernel_api::input_intent::InputIntent) -> Option<String> {
    let reference = intent.get("sharedContextRefs")?.as_array()?.first()?;
    (reference["kind"] == rust_cli_kernel_api::shared_context::REF_KIND)
        .then(|| reference["context_id"].as_str().map(str::to_owned))
        .flatten()
}

/// Fork: the typed input (the message that kept the prompt's id) gets the quote block after its first text block
/// (Node `withConversationQuotes`; quotes alone become its text) and carries the intent to the store and the rows.
fn attach_intent(
    messages: &mut [Message],
    prompt: &MessageId,
    intent: Box<rust_cli_kernel_api::input_intent::InputIntent>,
) {
    let Some(user) = messages.iter_mut().find_map(|message| match message {
        Message::User(user) if user.id == *prompt && user.origin == UserOrigin::Human => Some(user),
        _ => None,
    }) else {
        return;
    };
    match user.content.iter_mut().find_map(|block| match block {
        ContentBlock::Text { text } => Some(text),
        _ => None,
    }) {
        Some(text) => *text = intent.compose(text),
        None => {
            let text = intent.compose("");
            if !text.is_empty() {
                user.content.insert(0, ContentBlock::Text { text });
            }
        }
    }
    user.intent = Some(intent);
}
