//! Stop / SubagentStop hooks（docs/specs/rust-cli/hooks.md §7）：回合要正常结束时运行。hooks crate 已把要提交的文本渲染成消息，这里只提交并
//! 决定继续还是结束。

use rust_cli_kernel_api::hooks::{
    HookContext, HookEvent, HookEventName, HookInvocation, HookOutcome, NodeHookFields,
};
use rust_cli_kernel_api::message::{ContentBlock, Message};
use rust_cli_kernel_api::model::{ModelSelection, QuerySource};
use rust_cli_kernel_api::orchestration::QueryError;
use serde_json::{Map, Value, json};

use crate::limits::{CONSECUTIVE_STOP_BLOCKS, NODE_STOP_CONTINUATIONS};
use crate::respond::commit;
use crate::{RunScope, StopContinuations};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopHook {
    /// 照常结束。
    End,
    /// hook 阻止继续（`prevent_continuation`）：结束说明已提交，以 `stop_hook_prevented` 结束（query.md §3）。
    Prevented,
    /// hook 阻塞了结束：反馈已提交，再请求一次（`stop_hook_blocking`）。Fork: or an unmet `/goal` continues the turn
    /// ([`Continuation::Goal`]).
    Continue(Continuation),
}

/// Fork: what continued the turn. Under [`StopContinuations::NodeTurn`] only [`Continuation::Hook`] counts toward
/// the hook cap; an unmet `/goal` is a new Node turn (`inputSource: "goal-continuation"`, core
/// `runtime/methods/target.ts` `executeTargetContinuationCommand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Continuation {
    Hook,
    Goal,
}

/// The Stop counts of the run so far (see `LoopState` in `run.rs`).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StopCounts {
    /// The turn has already continued after a Stop hook (`stop_hook_active`).
    pub active: bool,
    /// Stop hook blocks so far (consecutive, or the whole run under `NodeTurn`).
    pub blocked: u32,
    /// Fork: goal continuations under [`StopContinuations::NodeTurn`].
    pub goals: u32,
    /// Fork: the tool calls the turn has run, for Node's `toolCallCount`.
    pub tool_calls: u32,
}

/// 最后一条 assistant 的文本块用 `\n` 连接后去空白；没有文本时省略。
fn last_assistant_text(history: &[Message]) -> Option<String> {
    let assistant = history.iter().rev().find_map(|message| match message {
        Message::Assistant(assistant) => Some(assistant),
        _ => None,
    })?;
    let text = assistant
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(text.trim().to_owned()).filter(|text| !text.is_empty())
}

/// 输入 JSON 的事件专属字段（键序固定）。
fn payload(scope: &RunScope, source: &QuerySource, active: bool, last: Option<String>) -> Value {
    let mut payload = Map::new();
    payload.insert("stop_hook_active".into(), json!(active));
    if let QuerySource::Subagent(agent_type) = source {
        let agent = scope.agent.as_ref().map(ToString::to_string);
        payload.insert("agent_id".into(), json!(agent.unwrap_or_default()));
        payload.insert("agent_transcript_path".into(), json!(""));
        payload.insert("agent_type".into(), json!(agent_type));
    }
    if let Some(last) = last {
        payload.insert("last_assistant_message".into(), json!(last));
    }
    payload.insert("background_tasks".into(), json!([]));
    payload.insert("session_crons".into(), json!([]));
    Value::Object(payload)
}

/// Fork: the Stop / SubagentStop dispatch's runs as a `QueryEvent::HookInvocation` (HK-UP-01), reported when the
/// dispatch finished, before its context commits; none without a run.
fn invocation(name: HookEventName, outcome: &HookOutcome) -> Option<HookInvocation> {
    let id = outcome.invocation.clone()?;
    (!outcome.runs.is_empty()).then(|| HookInvocation {
        id,
        hook_event: name,
        tool_use: None,
        tool_name: None,
        runs: outcome.runs.clone(),
    })
}

/// Fork: report the dispatch under `hook_rows` (HK-UP-01): Node appends the row at the dispatch's first event, so the
/// event goes out before the Stop context commits.
async fn report(scope: &RunScope, name: HookEventName, outcome: &HookOutcome) {
    if !scope.parts.limits.hook_rows {
        return;
    }
    if let Some(invocation) = invocation(name, outcome) {
        let _ = scope
            .sink
            .emit(rust_cli_kernel_api::orchestration::QueryEvent::HookInvocation { invocation })
            .await;
    }
}

/// `counts`: the run's Stop counts. `selection` is the run's model (the `/goal` transcript is normalized for it).
pub(crate) async fn stop_hooks(
    scope: &RunScope,
    history: &mut Vec<Message>,
    source: &QuerySource,
    selection: &ModelSelection,
    counts: StopCounts,
) -> Result<StopHook, QueryError> {
    let StopCounts {
        active, blocked, ..
    } = counts;
    if scope.abort.is_aborted() {
        return Ok(StopHook::End);
    }
    let (name, agent_type) = match source {
        QuerySource::Subagent(agent_type) => {
            (HookEventName::SubagentStop, Some(agent_type.clone()))
        }
        _ => (HookEventName::Stop, None),
    };
    // 会话当前的主模型与目标：一次读取（工作线 F134：以前分两次问会话 actor）。
    let view = scope.view().await;
    let event = HookEvent {
        context: HookContext {
            mode: Some(scope.mode),
            agent: scope.agent.clone(),
            agent_type,
            cwd: None,
            run: Some(scope.run.clone()),
            // 会话当前的主模型（owner 是会话 actor，model.md §6.1）。
            selection: view.selection,
            session_mode: None,
            node: NodeHookFields {
                turn: view.turn_id,
                // Node has no SubagentStop event.
                tool_calls: (name == HookEventName::Stop).then_some(counts.tool_calls),
                ..NodeHookFields::default()
            },
        },
        ..HookEvent::new(
            name,
            scope.session.clone(),
            scope.workspace.clone(),
            payload(scope, source, active, last_assistant_text(history)),
        )
    };
    // 会话有目标时，目标的评估与配置的 Stop hooks 一起跑（会话级的 Stop hook，goal.md §4）。
    let goal = crate::goal::due(scope, source, view.goal);
    if scope.parts.limits.stop_continuations == StopContinuations::NodeTurn {
        return node_turn(scope, history, selection, event, goal, counts).await;
    }
    let hooks = scope
        .parts
        .hooks
        .run(event.clone(), scope.abort.token().clone());
    let (outcome, checked) = match goal {
        Some(condition) => {
            let check = crate::goal::evaluate(scope, event, condition.clone(), history, selection);
            let (outcome, verdict) = futures_util::future::join(hooks, check).await;
            (outcome, Some((condition, verdict)))
        }
        None => (hooks.await, None),
    };
    let prevent = outcome.prevent_continuation;
    let mut block = !prevent && !outcome.messages.is_empty();
    let over_cap = blocked + 1 > StopContinuations::Consecutive.cap();
    report(scope, name, &outcome).await;
    for message in outcome.messages {
        commit(scope, history, message).await?;
    }
    // 中止时不报告判定（直接返回）。
    if let Some((condition, verdict)) = checked.filter(|_| !scope.abort.is_aborted()) {
        let not_met = crate::goal::report(scope, history, condition, verdict).await?;
        block |= not_met && !prevent;
    }
    // 修正（工作线 F134，modularity.md §7 F131-1）：以前阻止继续也按 `End` 照常结束，`-p` 写 `completed`；对照实现
    // 在看阻塞反馈之前以 `stop_hook_prevented` 结束。
    if prevent {
        return Ok(StopHook::Prevented);
    }
    if !block {
        return Ok(StopHook::End);
    }
    if over_cap {
        // 应另外显示一条警告（`A hook blocked the turn from ending N consecutive times …`）；
        // 这里还没有只供显示的提示消息，先记日志（query.md §6）。
        tracing::warn!(
            blocked = blocked + 1,
            "stop hooks blocked the turn too many times"
        );
        return Ok(StopHook::End);
    }
    Ok(StopHook::Continue(Continuation::Hook))
}

/// Fork: the Node desktop rule (specs/fork-rust-agent-parity.md "Stop continuation cap"). Node checks the goal only
/// once the turn ends (after its Stop hooks, the loop in core `runtime/methods/target-continuation-loop.ts`), and an
/// unmet goal starts a new turn with its own hook count (`target.ts` `executeTargetContinuationCommand`). So the goal
/// is evaluated only when the hooks let the turn end, and an unmet verdict always continues: it is never written and
/// then ended. Past [`CONSECUTIVE_STOP_BLOCKS`] goal continuations in one run the goal is not evaluated (a bound Node
/// does not have). Under `node_desktop` the session hands the query no goal (`session/src/turn.rs` `run_view`), so this
/// branch runs only in the query's own tests.
async fn node_turn(
    scope: &RunScope,
    history: &mut Vec<Message>,
    selection: &ModelSelection,
    event: HookEvent,
    goal: Option<String>,
    counts: StopCounts,
) -> Result<StopHook, QueryError> {
    let outcome = scope
        .parts
        .hooks
        .run(event.clone(), scope.abort.token().clone())
        .await;
    report(scope, event.name, &outcome).await;
    if outcome.prevent_continuation {
        for message in outcome.messages {
            commit(scope, history, message).await?;
        }
        return Ok(StopHook::Prevented);
    }
    if !outcome.messages.is_empty() {
        // Node writes the Stop context only when the turn continues (`turn-stop.ts`); at its cap it is dropped.
        if counts.blocked < NODE_STOP_CONTINUATIONS {
            for message in outcome.messages {
                commit(scope, history, message).await?;
            }
            return Ok(StopHook::Continue(Continuation::Hook));
        }
        tracing::warn!(
            blocked = counts.blocked + 1,
            "stop hooks blocked the turn too many times"
        );
    }
    let Some(condition) = goal.filter(|_| counts.goals < CONSECUTIVE_STOP_BLOCKS) else {
        return Ok(StopHook::End);
    };
    let verdict = crate::goal::evaluate(scope, event, condition.clone(), history, selection).await;
    // An aborted run reports no verdict.
    if scope.abort.is_aborted() {
        return Ok(StopHook::End);
    }
    if crate::goal::report(scope, history, condition, verdict).await? {
        return Ok(StopHook::Continue(Continuation::Goal));
    }
    Ok(StopHook::End)
}

#[cfg(test)]
#[path = "stop_hooks_tests.rs"]
mod tests;
