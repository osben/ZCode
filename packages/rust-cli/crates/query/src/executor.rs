//! 流式工具执行器。
//!
//! - tool_use 块一结束就加入；并发安全的调用可与其他并发安全的调用同时执行，其余单独执行；
//! - 结果按加入顺序交付：并发安全的调用之间按完成先后，但不越过一个仍在执行的不安全调用；
//! - Bash 出错不取消其余调用（执行器没有 sibling error，R4 F3）；
//! - 中断：用户中断时全部换成拒绝结果；提交新输入引起的中断只取消 `InterruptBehavior::Cancel` 的工具；
//! - 每次执行前先经 sink 登记操作意图（spec §6 规则 3）。

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use async_trait::async_trait;
use futures_util::future::{BoxFuture, FutureExt, join};
use futures_util::stream::{FuturesUnordered, StreamExt};
use rust_cli_kernel_api::abort::AbortReason;
use rust_cli_kernel_api::checkpoint::DISPLAY_KEY;
use rust_cli_kernel_api::env::Origin;
use rust_cli_kernel_api::ids::{MessageId, ToolUseId};
use rust_cli_kernel_api::message::{
    ContentBlock, Message, READ_TRUNCATION_NOTICE, ToolResultContent, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::metering::{CallStatus, ToolCall};
use rust_cli_kernel_api::nested_instructions::{self, NestedCall, NestedReservation};
use rust_cli_kernel_api::orchestration::{QueryEvent, ToolExecution, ToolStart};
use rust_cli_kernel_api::side_effect::is_workspace_mutating_call;
use rust_cli_kernel_api::tool::{InterruptBehavior, Tool, ToolOutput, ToolUseContext};
use rust_cli_kernel_api::tool_names::DEFERRED_TOOL_CALL;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::RunScope;
use crate::RunSink;
use crate::ToolHookContexts;
use crate::mcp_wait;
use crate::texts;

const PROGRESS: usize = 32;

enum Status {
    Queued,
    Executing,
    /// tool_result 与执行管线排在它前后的消息（hook 的附加上下文、Skill 的正文，
    /// docs/specs/rust-cli/ext.md §2.4），按提交顺序。Fork: under the node batch order the call's held
    /// attachments (hook contexts, batch notices) are kept apart until the batch's last result.
    Completed(Vec<Ready>, Held),
    Yielded,
}

/// Fork (Node `toolBatchModelEntries`): the attachments held until the batch's last result — the hook contexts first,
/// then the batch notices (Read's partial view), both in result order.
#[derive(Default)]
struct Held {
    contexts: Vec<Message>,
    notices: Vec<Message>,
}

/// 可以交付的一条消息；tool_result 带这次调用的计量，与它同批提交（docs/specs/rust-cli/usage.md §2.3）。
pub(crate) struct Ready {
    pub(crate) message: Message,
    pub(crate) call: Option<ToolCall>,
}

impl Ready {
    fn plain(message: Message) -> Self {
        Self {
            message,
            call: None,
        }
    }
}

/// 结果里文字的 UTF-8 字节数（Node 没有序列化信息时 `outputSizeBytes` 的算法）。
fn output_bytes(output: &ToolOutput) -> u64 {
    output
        .content
        .iter()
        .map(|content| match content {
            ToolResultContent::Text { text } => text.len() as u64,
            _ => 0,
        })
        .sum()
}

struct Tracked {
    id: ToolUseId,
    name: String,
    input: Value,
    tool: Option<Arc<dyn Tool>>,
    safe: bool,
    assistant: MessageId,
    status: Status,
    /// 执行器开工的时刻（计量，usage.md §2.3）；没有开工就有结果时为 None。
    started_at: Option<u64>,
    /// 找不到、但它的 MCP 服务器在首次连接：执行时先等工具出现（ext.md §3.8，修复线 F36）。
    waits_for_mcp: bool,
}

pub(crate) struct ToolBatch {
    scope: Arc<RunScope>,
    tools: Vec<Tracked>,
    running: FuturesUnordered<BoxFuture<'static, (usize, ToolExecution)>>,
    /// 这次模型响应里等连接中服务器已用的时间（按响应记的预算，ext.md §3.8）。
    mcp_waited: Arc<AtomicU64>,
    /// 本批有工具的 hook 要求停止（`continue: false`，hooks.md §6）：结果都提交后以 `hook_stopped` 结束。
    stop_requested: bool,
    /// Fork: a failed `CronCreate` hit the automation limit: calls that have not started are cancelled
    /// (specs/fork-rust-automations.md "Create limit").
    automation_limit: bool,
    /// Fork (node batch order): the held attachments of the results handed out so far, in their order; committed
    /// after the batch's last result ([`Self::take_held`]).
    held: Held,
    /// Fork (specs/fork-rust-nested-agents-md.md, N8): the nested AGENTS.md files this response delivered, which the
    /// history does not show yet. The batch is one model response, so it is the settlement point.
    reservation: NestedReservation,
}

/// What a call named `DeferredToolCall` becomes (see [`crate::deferred_call`]).
enum Unwrapped {
    Direct,
    Target(String, Value),
    Refused(String),
}

pub(crate) fn text_output(text: String) -> ToolOutput {
    ToolOutput {
        content: vec![ToolResultContent::Text { text }],
        is_error: true,
        display: Value::Null,
    }
}

/// 工具结束后才被中止时给模型的结果：中断文本。工具已经写完的文件仍要能回退（写入
/// 前已把文件记进 file history），所以带上原输出的 checkpoint，只带它（session-lifecycle.md §4.2）。
/// 以前整个输出被换掉，这次写入的 checkpoint 随之丢失。
fn interrupted(text: String, real: &ToolOutput) -> ToolOutput {
    let mut output = text_output(text);
    let checkpoint = &real.display[DISPLAY_KEY];
    if !checkpoint.is_null() {
        output.display = json!({ DISPLAY_KEY: checkpoint });
    }
    output
}

impl ToolBatch {
    pub(crate) fn new(scope: Arc<RunScope>) -> Self {
        Self {
            scope,
            tools: Vec::new(),
            running: FuturesUnordered::new(),
            mcp_waited: Arc::default(),
            stop_requested: false,
            automation_limit: false,
            held: Held::default(),
            reservation: NestedReservation::default(),
        }
    }

    pub(crate) fn add(&mut self, id: ToolUseId, name: String, input: Value, assistant: MessageId) {
        // Fork (specs/fork-rust-tool-search-mode.md): a `DeferredToolCall` runs as its target; a refused wrapper is the
        // call's result, as an unknown tool is.
        let (name, input) = match self.unwrap_deferred(&name, &input) {
            Unwrapped::Direct => (name, input),
            Unwrapped::Target(name, input) => (name, input),
            Unwrapped::Refused(message) => {
                self.refuse(id, name, input, assistant, &message);
                return;
            }
        };
        // Fork: the session's tool for this name (an incognito profile may hide a namesake).
        let tool = self.scope.parts.tools.find_for(&self.scope.session, &name);
        // 找不到、它的服务器在首次连接时排成不可并发的调用，执行时再等。
        let waits_for_mcp = tool.is_none() && mcp_wait::connecting(&self.scope, &name);
        let (safe, status) = match &tool {
            Some(tool) => (tool.is_concurrency_safe(&input), Status::Queued),
            None if waits_for_mcp => (false, Status::Queued),
            None => {
                let output = text_output(texts::no_such_tool(&name));
                let call = self.tool_call(&id, &name, None, &output, CallStatus::Error);
                let message = self.result(&id, &assistant, output);
                (
                    true,
                    Status::Completed(
                        vec![Ready {
                            message,
                            call: Some(call),
                        }],
                        Held::default(),
                    ),
                )
            }
        };
        self.tools.push(Tracked {
            id,
            name,
            input,
            tool,
            safe,
            assistant,
            status,
            started_at: None,
            waits_for_mcp,
        });
        self.process_queue();
    }

    /// Whether this request carried `DeferredToolCall` (the session's Host mode is on and the registry has the tool for
    /// the session), then Node's `resolveDeferredToolCall`.
    fn unwrap_deferred(&self, name: &str, input: &Value) -> Unwrapped {
        if name != DEFERRED_TOOL_CALL {
            return Unwrapped::Direct;
        }
        let scope = &self.scope;
        let setting = crate::deferred::session_setting(
            scope.parts.tool_search_modes.as_deref(),
            scope.parts.limits.tool_search,
            &scope.session,
            None,
        );
        let find = |target: &str| scope.parts.tools.find_for(&scope.session, target);
        let available = setting.allows() && find(DEFERRED_TOOL_CALL).is_some();
        match crate::deferred_call::resolve(available, find, name, input) {
            crate::deferred_call::Resolved::Direct => Unwrapped::Direct,
            crate::deferred_call::Resolved::Target { name, input } => {
                Unwrapped::Target(name, input)
            }
            crate::deferred_call::Resolved::Refused(message) => Unwrapped::Refused(message),
        }
    }

    /// A call that is answered at once with an error and never runs.
    fn refuse(
        &mut self,
        id: ToolUseId,
        name: String,
        input: Value,
        assistant: MessageId,
        message: &str,
    ) {
        let output = text_output(format!("<tool_use_error>{message}</tool_use_error>"));
        let call = self.tool_call(&id, &name, None, &output, CallStatus::Error);
        let message = self.result(&id, &assistant, output);
        self.tools.push(Tracked {
            id,
            name,
            input,
            tool: None,
            safe: true,
            assistant,
            status: Status::Completed(
                vec![Ready {
                    message,
                    call: Some(call),
                }],
                Held::default(),
            ),
            started_at: None,
            waits_for_mcp: false,
        });
        self.process_queue();
    }

    /// 一次调用的计量：开工时刻没有时等于结束时刻。
    fn tool_call(
        &self,
        id: &ToolUseId,
        name: &str,
        started_at: Option<u64>,
        output: &ToolOutput,
        status: CallStatus,
    ) -> ToolCall {
        let completed_at = self.scope.parts.clock.now_ms();
        ToolCall {
            tool_use: id.clone(),
            name: name.to_owned(),
            started_at_ms: started_at.unwrap_or(completed_at),
            completed_at_ms: completed_at,
            status,
            output_bytes: output_bytes(output),
        }
    }

    fn can_execute(&self, safe: bool) -> bool {
        let executing: Vec<_> = self
            .tools
            .iter()
            .filter(|tool| matches!(tool.status, Status::Executing))
            .collect();
        executing.is_empty() || (safe && executing.iter().all(|tool| tool.safe))
    }

    fn process_queue(&mut self) {
        for index in 0..self.tools.len() {
            if !matches!(self.tools[index].status, Status::Queued) {
                continue;
            }
            if self.can_execute(self.tools[index].safe) {
                self.start(index);
            } else if !self.tools[index].safe {
                break;
            }
        }
    }

    /// 这个调用现在应当被取消的原因；没有时为 None。
    fn abort_text(&self, tool: &Tracked) -> Option<String> {
        match self.scope.abort.reason() {
            // 退出（修复线 F38）同用户中断：全部取消，进程树经取消路径回收。
            Some(AbortReason::User | AbortReason::Shutdown) => {
                Some(texts::REJECT_MESSAGE.to_owned())
            }
            Some(AbortReason::Submit) => {
                let cancels = tool
                    .tool
                    .as_ref()
                    .is_some_and(|tool| tool.interrupt_behavior() == InterruptBehavior::Cancel);
                cancels.then(|| texts::REJECT_MESSAGE.to_owned())
            }
            None => None,
        }
    }

    fn start(&mut self, index: usize) {
        let text = self.abort_text(&self.tools[index]).or_else(|| {
            self.automation_limit
                .then(|| rust_cli_kernel_api::automation::CANCELLED_AFTER_TURN_STOP.to_owned())
        });
        if let Some(text) = text {
            let tracked = &self.tools[index];
            let output = text_output(text);
            // 被换成拒绝结果的调用都来自用户中断（含提交新输入）：Cancelled。
            let call = self.tool_call(
                &tracked.id,
                &tracked.name,
                None,
                &output,
                CallStatus::Cancelled,
            );
            let message = self.result(&tracked.id, &tracked.assistant, output);
            self.tools[index].status = Status::Completed(
                vec![Ready {
                    message,
                    call: Some(call),
                }],
                Held::default(),
            );
            return;
        }
        let started_at = self.scope.parts.clock.now_ms();
        let tracked = &mut self.tools[index];
        tracked.status = Status::Executing;
        tracked.started_at = Some(started_at);
        let scope = self.scope.clone();
        let cancel = self.scope.abort.token().child_token();
        let (id, name, input) = (
            tracked.id.clone(),
            tracked.name.clone(),
            tracked.input.clone(),
        );
        let run = match (tracked.tool.clone(), tracked.waits_for_mcp) {
            (Some(tool), _) => execute(scope, tool, id, name, input, cancel).boxed(),
            (None, true) => {
                let waited = self.mcp_waited.clone();
                execute_when_connected(scope, id, name, input, cancel, waited).boxed()
            }
            (None, false) => return,
        };
        self.running
            .push(run.map(move |output| (index, output)).boxed());
    }

    /// The call the last `add` put in the batch, when it will run (Node `ToolCallScheduled`). An unknown tool's
    /// immediate result is not scheduled, so nothing waits for it to finish.
    pub(crate) fn scheduled(&self) -> Option<(ToolUseId, String, Value)> {
        let tracked = self.tools.last()?;
        (!matches!(tracked.status, Status::Completed(..))).then(|| {
            (
                tracked.id.clone(),
                tracked.name.clone(),
                tracked.input.clone(),
            )
        })
    }

    /// 这次响应里加入的调用数（日志用）。
    pub(crate) fn len(&self) -> usize {
        self.tools.len()
    }

    pub(crate) fn has_running(&self) -> bool {
        !self.running.is_empty()
    }

    pub(crate) fn has_unfinished(&self) -> bool {
        self.tools
            .iter()
            .any(|tool| !matches!(tool.status, Status::Yielded))
    }

    /// 下一个结束的调用。可以安全地放进 `select!`：没被选中时不会丢结果。
    pub(crate) async fn next_done(&mut self) -> Option<(usize, ToolExecution)> {
        self.running.next().await
    }

    /// 等下一个执行中的调用结束并处理它；没有执行中的调用时立即返回 false。
    pub(crate) async fn next_completion(&mut self, history: &[Message]) -> bool {
        let Some((index, output)) = self.next_done().await else {
            return false;
        };
        self.complete(index, output, history).await;
        true
    }

    /// 本批有没有工具的 hook 要求停止（被中止的调用不算：它只交付拒绝结果）。
    pub(crate) fn stop_requested(&self) -> bool {
        self.stop_requested
    }

    /// Fork: a call of this batch failed with the automation create limit.
    pub(crate) fn automation_limit(&self) -> bool {
        self.automation_limit
    }

    /// Fork (specs/fork-rust-nested-agents-md.md, N9): the nested AGENTS.md reminder for the result of call `index`, as the
    /// context builder finds it from the run's `history`. Only a call that returned and was not cancelled, and only a
    /// result of text blocks.
    async fn nested_reminder(
        &mut self,
        index: usize,
        output: &ToolOutput,
        history: &[Message],
    ) -> Option<String> {
        let tracked = &self.tools[index];
        let text = nested_instructions::result_text(&output.content)?;
        let call = NestedCall {
            session: &self.scope.session,
            workspace: &self.scope.workspace,
            tool: &tracked.name,
            input: &tracked.input,
            text: &text,
        };
        // Node skips discovery on the call's abort signal. A stalled file system must not hold the loop or Stop: a Stop
        // or shutdown drops the discovery; a steering submit lets it finish (the call still runs to its end then).
        let token = self.scope.abort.token().clone();
        let discovery =
            self.scope
                .parts
                .context
                .tool_result_reminder(call, history, &mut self.reservation);
        tokio::pin!(discovery);
        let mut watching = true;
        loop {
            tokio::select! {
                found = &mut discovery => return found,
                () = token.cancelled(), if watching => {
                    if matches!(
                        self.scope.abort.reason(),
                        Some(AbortReason::User | AbortReason::Shutdown)
                    ) {
                        return None;
                    }
                    watching = false;
                }
            }
        }
    }

    /// 处理一个结束的调用（[`Self::next_done`] 的结果）。`history` is the run's messages so far.
    pub(crate) async fn complete(
        &mut self,
        index: usize,
        execution: ToolExecution,
        history: &[Message],
    ) {
        // 修 bug（缺陷 D3，hooks.md §6）：以前这里用 `..` 丢掉了 `prevent_continuation`，hook 的停止说明照常提交，
        // 回合却继续请求模型。现在记下来，本批结果都提交后由 `respond` 以 `hook_stopped` 结束。
        let ToolExecution {
            output,
            before,
            after,
            prevent_continuation,
            automation_limit,
            hook_invocations,
            returned,
        } = execution;
        // 被中止的调用只交付拒绝结果，不带执行管线的其他消息与停止请求；写入的 checkpoint 保留。
        let (output, before, after, status) = match self.abort_text(&self.tools[index]) {
            Some(text) => (
                interrupted(text, &output),
                Vec::new(),
                Vec::new(),
                CallStatus::Cancelled,
            ),
            None => {
                self.stop_requested |= prevent_continuation;
                self.automation_limit |= automation_limit;
                let status = if output.is_error {
                    CallStatus::Error
                } else {
                    CallStatus::Completed
                };
                (output, before, after, status)
            }
        };
        let tracked = &self.tools[index];
        let call = self.tool_call(
            &tracked.id,
            &tracked.name,
            tracked.started_at,
            &output,
            status,
        );
        log_finished(&self.scope, tracked, &output, &call);
        // Fork: the call's hook dispatches are reported around its result (HK-UP-01): the toolBefore lane
        // (PreToolUse, PermissionRequest) before it, the toolAfter lane (PostToolUse, PostToolUseFailure) after it.
        // An aborted call keeps its dispatches: its hooks still ran.
        for invocation in hook_invocations.iter().filter(|invocation| {
            matches!(
                invocation.hook_event,
                rust_cli_kernel_api::hooks::HookEventName::PreToolUse
                    | rust_cli_kernel_api::hooks::HookEventName::PermissionRequest
            )
        }) {
            let _ = self
                .scope
                .sink
                .emit(QueryEvent::HookInvocation {
                    invocation: invocation.clone(),
                })
                .await;
        }
        let _ = self
            .scope
            .sink
            .emit(QueryEvent::ToolFinished {
                tool_use: tracked.id.clone(),
                output: output.clone(),
            })
            .await;
        for invocation in hook_invocations.iter().filter(|invocation| {
            !matches!(
                invocation.hook_event,
                rust_cli_kernel_api::hooks::HookEventName::PreToolUse
                    | rust_cli_kernel_api::hooks::HookEventName::PermissionRequest
            )
        }) {
            let _ = self
                .scope
                .sink
                .emit(QueryEvent::HookInvocation {
                    invocation: invocation.clone(),
                })
                .await;
        }
        // Fork: the reminder is part of the result the model sees, not of the row the UI shows (the event above carried
        // the raw output).
        let reminder = if returned && status != CallStatus::Cancelled {
            self.nested_reminder(index, &output, history).await
        } else {
            None
        };
        let mut output = output;
        if let Some(reminder) = &reminder {
            nested_instructions::append(&mut output.content, reminder);
        }
        let tracked = &self.tools[index];
        let message = self.result(&tracked.id, &tracked.assistant, output);
        let mut messages: Vec<Ready> = before.into_iter().map(Ready::plain).collect();
        messages.push(Ready {
            message,
            call: Some(call),
        });
        // Fork (Node `toolBatchModelEntries`): the hook contexts and the batch notices wait for the batch's last
        // result, the notices after every context; the rest of `after` (blocking errors, the stop text, the tool's
        // own follow-up messages) stays with this result.
        let mut held = Held::default();
        let after = match self.scope.parts.limits.tool_hook_contexts {
            ToolHookContexts::PerCall => after,
            ToolHookContexts::NodeBatch => {
                let mut rest = Vec::new();
                for message in after {
                    if is_hook_context(&message) {
                        held.contexts.push(message);
                    } else if is_batch_notice(&message) {
                        held.notices.push(message);
                    } else {
                        rest.push(message);
                    }
                }
                rest
            }
        };
        messages.extend(after.into_iter().map(Ready::plain));
        self.tools[index].status = Status::Completed(messages, held);
        self.process_queue();
    }

    /// 可以交付的结果（按规则保持顺序）。
    pub(crate) fn take_ready(&mut self) -> Vec<Ready> {
        let mut ready = Vec::new();
        for tool in &mut self.tools {
            match &tool.status {
                Status::Yielded | Status::Queued => {}
                Status::Completed(..) => {
                    if let Status::Completed(messages, held) =
                        std::mem::replace(&mut tool.status, Status::Yielded)
                    {
                        ready.extend(messages);
                        self.held.contexts.extend(held.contexts);
                        self.held.notices.extend(held.notices);
                    }
                }
                Status::Executing if !tool.safe => break,
                Status::Executing => {}
            }
        }
        ready
    }

    /// Fork (node batch order): the held hook contexts and then the batch notices, once every result of the batch
    /// was committed (Node `toolBatchModelEntries`: `[...hookContexts, ...batchNotices]`).
    pub(crate) fn take_held(&mut self) -> Vec<Ready> {
        let held = std::mem::take(&mut self.held);
        held.contexts
            .into_iter()
            .chain(held.notices)
            .map(Ready::plain)
            .collect()
    }

    fn result(&self, id: &ToolUseId, assistant: &MessageId, output: ToolOutput) -> Message {
        Message::User(UserMessage {
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
            intent: None,
            id: self.scope.parts.ids.message(),
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: output.content,
                is_error: output.is_error,
            }],
            origin: UserOrigin::ToolResult {
                assistant: assistant.clone(),
            },
        })
    }
}

/// A tool hook's additional context (the hooks' `hook_additional_context` attachment).
fn is_hook_context(message: &Message) -> bool {
    matches!(message, Message::Attachment(attachment) if attachment.source == "hook_additional_context")
}

/// A tool's batch notice (Node `formatBatchNotice`; the tools crate sends Read's partial view as the
/// [`READ_TRUNCATION_NOTICE`] attachment). Like a hook context it is held to the batch's end, after every
/// held context.
fn is_batch_notice(message: &Message) -> bool {
    matches!(message, Message::Attachment(attachment) if attachment.source == READ_TRUNCATION_NOTICE)
}

/// 工具结束的日志（logging.md §4）：失败记 info，带错误文本的前 300 个字符（系统文字，不是用户内容）；
/// 成功只在开发构建记 debug。
/// 耗时与用量行同一份（`ToolCall`，usage.md §2.3）。
fn log_finished(scope: &RunScope, tracked: &Tracked, output: &ToolOutput, call: &ToolCall) {
    let duration_ms = call.completed_at_ms.saturating_sub(call.started_at_ms);
    if !output.is_error {
        tracing::debug!(event = "tool.end", session = %scope.session, tool_use = %tracked.id, tool = %tracked.name, duration_ms, "tool finished");
        return;
    }
    let head: String = output
        .content
        .iter()
        .find_map(|part| match part {
            // 截取只定义在 base 的 `log_text::head`（F58：以前这里与 ext 各写一份）。
            ToolResultContent::Text { text } => Some(rust_cli_base::log_text::head(text)),
            _ => None,
        })
        .unwrap_or_default();
    tracing::info!(
        event = "tool.failed",
        session = %scope.session,
        tool_use = %tracked.id,
        tool = %tracked.name,
        duration_ms,
        error = %head,
        "tool failed"
    );
}

/// 找不到、它的 MCP 服务器在首次连接的调用：先等工具出现（ext.md §3.8），找到了照常执行，否则回 `No such tool
/// available`。等的时候被中止时给中断文本，用户中断由 [`ToolBatch::complete`] 照常换成拒绝结果。
async fn execute_when_connected(
    scope: Arc<RunScope>,
    id: ToolUseId,
    name: String,
    input: Value,
    cancel: CancellationToken,
    waited: Arc<AtomicU64>,
) -> ToolExecution {
    match mcp_wait::wait_for_tool(&scope, &name, &waited, &cancel).await {
        Some(tool) => execute(scope, tool, id, name, input, cancel).await,
        None if cancel.is_cancelled() => {
            ToolExecution::output(text_output(texts::REJECT_MESSAGE.to_owned()))
        }
        None => ToolExecution::output(text_output(texts::no_such_tool(&name))),
    }
}

/// 执行一个调用：登记意图 → 通知开始 → 执行管线（进度同时转发）。管线排在结果前后的消息一并交出。
pub(crate) async fn execute(
    scope: Arc<RunScope>,
    tool: Arc<dyn Tool>,
    id: ToolUseId,
    name: String,
    input: Value,
    cancel: CancellationToken,
) -> ToolExecution {
    // 不再先落库操作意图（工作线 F119）：没有读者，执行侧也不按 operationId 重放。
    let operation = scope.parts.operations.next(
        scope.workspace.environment.clone(),
        Origin::Agent {
            session: scope.session.clone(),
            run: scope.run.clone(),
        },
    );
    tracing::debug!(event = "tool.scheduled", session = %scope.session, tool_use = %id, tool = %name, "tool scheduled");
    // The call is scheduled before hooks and the permission check (Node `ToolCallScheduled`): its card exists from here.
    let _ = scope
        .sink
        .emit(QueryEvent::ToolScheduled {
            tool_use: id.clone(),
            name: name.clone(),
            input: input.clone(),
        })
        .await;
    // It starts only once admitted (Node `ToolCallStarted`, after the permission check): the pipeline calls this.
    // Node `onMutating` is decided on the admitted input, in `started`: the hooks may rewrite the scheduled input.
    let started = Arc::new(StartSignal::new(
        scope.sink.clone(),
        tool.clone(),
        id.clone(),
        name,
    ));
    // 会话现在的模式与工作目录：一次读取（工作线 F134：以前分两次问会话 actor）。
    let view = scope.view().await;
    let context = ToolUseContext {
        session: scope.session.clone(),
        run: scope.run.clone(),
        tool_use: id.clone(),
        agent: scope.agent.clone(),
        workspace: view.workspace,
        mode: view.mode,
        base_mode: view.base_mode,
        cancel,
        // 缺省机器（R3，remote-exec.md §20.6）：主线程是本机，子代理是派生时给的机器；执行管线再按调用的 `machine` 换。
        machine: scope.default_machine_env(),
        controller: scope.parts.machines.controller(),
        artifacts: scope.parts.artifacts.clone(),
        interactions: scope.sink.clone(),
        session_ops: scope.sink.clone(),
        operation,
    };
    let (progress, mut updates) = mpsc::channel(PROGRESS);
    let run = scope
        .parts
        .executor
        .execute(tool, input, context, progress, started);
    let forward = async {
        while let Some(progress) = updates.recv().await {
            let event = QueryEvent::ToolProgress {
                tool_use: id.clone(),
                progress,
            };
            let _ = scope.sink.emit(event).await;
        }
    };
    let (output, ()) = join(run, forward).await;
    output
}

/// 调用通过准入后发出 `ToolStarted`（Node `ToolCallStarted` 在权限之后）；被拒绝的调用从不调用它。只发一次：
/// 第一次 `started` 取走载荷，之后的调用什么也不做，并且准入之后不再持有克隆的输入。
struct StartSignal {
    sink: Arc<dyn RunSink>,
    /// The call's tool: its workspace-mutating classification reads the admitted input (`started`).
    tool: Arc<dyn Tool>,
    pending: std::sync::Mutex<Option<StartedCall>>,
}

/// What `ToolStarted` carries, held until the call is admitted. The input is not held: `ToolStarted` carries the
/// admitted input, which `started` receives.
struct StartedCall {
    tool_use: ToolUseId,
    name: String,
}

impl StartSignal {
    fn new(sink: Arc<dyn RunSink>, tool: Arc<dyn Tool>, tool_use: ToolUseId, name: String) -> Self {
        Self {
            sink,
            tool,
            pending: std::sync::Mutex::new(Some(StartedCall { tool_use, name })),
        }
    }
}

#[async_trait]
impl ToolStart for StartSignal {
    async fn started(&self, admitted: &Value) {
        // The guard is dropped before the emit, so no lock is held across the await.
        let call = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(call) = call else {
            return;
        };
        // The input the call runs with, as Node's execution input (`call-runner.ts`): the card shows what runs.
        let _ = self
            .sink
            .emit(QueryEvent::ToolStarted {
                tool_use: call.tool_use,
                name: call.name,
                input: admitted.clone(),
            })
            .await;
        // Node `onMutating`: an admitted call the predicate classifies as a workspace write, on the input it runs with.
        if is_workspace_mutating_call(self.tool.as_ref(), admitted) {
            self.sink.tool_mutating().await;
        }
    }
}

#[cfg(test)]
#[path = "executor_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "executor_message_tests.rs"]
mod message_tests;

#[cfg(test)]
#[path = "executor_checkpoint_tests.rs"]
mod checkpoint_tests;

#[cfg(test)]
#[path = "executor_limit_tests.rs"]
mod limit_tests;

#[cfg(test)]
#[path = "executor_nested_tests.rs"]
mod nested_tests;
