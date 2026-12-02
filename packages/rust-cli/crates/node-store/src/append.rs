//! `MessageAppended` → Node message / part 记录（docs/specs/rust-cli/node-store.md §4.1、§4.2）。
//!
//! 记录模板与 Node 逐字节一致（`records`）；Node 记录里内核消息没有的字段（父消息、轮次、
//! provider、模式、目录）从库里读（`state`）。
use rust_cli_kernel_api::message::{
    AssistantMessage, ContentBlock, Message, StopReason, SystemMessage, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::store::{Fact, StoreError};
use serde_json::{Value, json};

use crate::facts::{Commit, unsupported};
use crate::ids::{created_at, part_id, turn_id};
use crate::records::{self, Assistant, UserPrompt};
use crate::repo::{messages, sessions};
use crate::state;
use crate::{OrStorage, storage};
use crate::{notices, tool_parts};

pub fn append(ctx: &Commit<'_>, message: &Message) -> Result<(), StoreError> {
    let id = message.id().as_str();
    // Fork: the hidden shared context message is stored at the import; a turn that attaches the context commits it again
    // because it is part of the live history, and Node writes no row for it at turn time.
    if matches!(message, Message::User(user) if matches!(&user.origin, UserOrigin::Meta { source }
        if source == rust_cli_kernel_api::shared_context::SOURCE))
    {
        return Ok(());
    }
    // message.id 是全库主键：同一个 id 再次追加说明内核重复提交，不能悄悄覆盖或叠加 part。
    if messages::exists(ctx.conn, id).storage()? {
        return Err(storage(format!("message {id} is already stored")));
    }
    match message {
        Message::User(user) => match &user.origin {
            UserOrigin::Human if notices::is_interrupt(user) => {
                notices::append_interrupt(ctx, user)
            }
            UserOrigin::Human if notices::is_bash_output(user) => {
                notices::append_bash_output(ctx, user)
            }
            UserOrigin::Human => append_user(ctx, user),
            UserOrigin::ToolResult { assistant } => tool_parts::settle(ctx, user, assistant),
            UserOrigin::Meta { source } => notices::append_meta(ctx, user, source),
            UserOrigin::CompactSummary => crate::compaction::append_summary(ctx, user),
        },
        Message::Assistant(assistant) => append_assistant(ctx, assistant),
        Message::Attachment(attachment) => notices::append_attachment(ctx, attachment),
        Message::System(SystemMessage::CompactBoundary(boundary)) => {
            crate::compaction::append_boundary(ctx, boundary)
        }
        Message::System(SystemMessage::Interrupted { .. }) => Err(unsupported("system message")),
    }
}

pub(crate) fn block_kind(block: &ContentBlock) -> &'static str {
    match block {
        ContentBlock::Text { .. } => "text",
        ContentBlock::Image { .. } => "image",
        ContentBlock::Video { .. } => "video",
        ContentBlock::Thinking { .. } => "thinking",
        ContentBlock::RedactedThinking { .. } => "redacted_thinking",
        ContentBlock::ToolUse { .. } => "tool_use",
        ContentBlock::ToolResult { .. } => "tool_result",
        // 不落库（同 Node）：WebSearch 的旁路请求里才用；主回复里端点自己产生的，query 组装时已去掉（工作线 F90，
        // docs/specs/rust-cli/query.md §1.9）。这里仍拒收，挡住没走 query 的写入。
        ContentBlock::ServerToolUse { .. } => "server_tool_use",
        ContentBlock::WebSearchToolResult { .. } => "web_search_tool_result",
        ContentBlock::File { .. } => "file",
        ContentBlock::ExternalTool(_) => "external_tool",
    }
}

/// Node's message `metadata` (`message-persistence.ts`): the input intent's keys, and `epilogueStart` when the turn has an
/// epilogue boundary, 0 included (Node tests `!== undefined`). None when neither is present. The intent is a `Map`, so
/// the object contract is in the type: an intent is never dropped for not being an object.
fn user_metadata(
    intent: Option<serde_json::Map<String, Value>>,
    epilogue_start: Option<usize>,
) -> Option<Value> {
    match (intent, epilogue_start) {
        (None, None) => None,
        (intent, epilogue_start) => {
            let mut object = intent.unwrap_or_default();
            if let Some(start) = epilogue_start {
                object.insert("epilogueStart".to_owned(), Value::from(start));
            }
            Some(Value::Object(object))
        }
    }
}

/// Node `persistUserPrompt`：user 消息与每个文本块一个 text part。会话还没有标题时按 Node
/// `titleFromInput` 取首条输入作标题（Node 在首条输入时建会话行）。
fn append_user(ctx: &Commit<'_>, user: &UserMessage) -> Result<(), StoreError> {
    let mut texts = Vec::with_capacity(user.content.len());
    // 粘贴的图片（tui-input.md §3.2）：文字 part 之后的 Node `file` part（`persistUserPrompt` 的附件顺序）。
    // Fork: App attachments are `file` parts in the same order (node-records `attached_file`).
    let mut media = Vec::new();
    for block in &user.content {
        match block {
            ContentBlock::Text { text } => texts.push(text.as_str()),
            ContentBlock::Image { .. } | ContentBlock::File { .. } => media.push(block),
            other => return Err(unsupported(&format!("user {} block", block_kind(other)))),
        }
    }
    let id = user.id.as_str();
    let created = created_at(id, ctx.now);
    if user
        .intent
        .as_deref()
        .is_some_and(|intent| intent.bot_group_source().is_some())
    {
        crate::project_rules::ensure_group_scope(ctx)?;
    }
    // Fork: an App input's quote block is its intent's (specs/fork-agent-runtime-selection.md, Conversation quotes in
    // Rust mode): the typed text is the text before that block, never a block parsed out of the text.
    let intent = user.intent.as_deref();
    let typed =
        |text: &str| -> String { intent.map_or(text, |intent| intent.typed(text)).to_owned() };
    // 批次的回合锚点指向这条输入时用锚点的轮次（会话 actor 生成，node-store.md §4，修复线 F6）。
    let turn = ctx
        .anchored_turn(id)
        .unwrap_or_else(|| turn_id(&(ctx.uuid)()));
    let info = records::user_message(&UserPrompt {
        id,
        session: ctx.session,
        created,
        selection: state::selection(ctx.conn, ctx.session).storage()?,
        turn: &turn,
        command: ctx.command,
        metadata: user_metadata(
            intent.map(|intent| {
                let shown = texts.first().map(|text| display_input(&typed(text)));
                rust_cli_node_records::input_intent::message_metadata(
                    intent,
                    shown.as_deref().unwrap_or_default(),
                )
            }),
            user.epilogue_start,
        ),
    });
    messages::save_message(ctx.conn, &info, ctx.now as i64).storage()?;
    ctx.opened(id, &turn);
    // Fork: an input that carries a shared context ref attaches the context in this transaction, like Node's
    // `promoteSessionInput`; a context that cannot be attached fails the commit and the message is rolled back.
    if let Some(refs) = intent.and_then(|intent| intent.fields().get("sharedContextRefs")) {
        crate::shared_context::attach(ctx.conn, ctx.session, id, refs, ctx.now as i64)?;
    }
    for text in &texts {
        // Node `persistUserPrompt(displayInput, …, {modelInput})`：text 是界面原文，模型文本在
        // `metadata.modelInput`（冷读取优先读它）。修复线 F2：bash 模式与 skill 命令以前把 `<bash-input>`、
        // `<command-message>` 标签当用户原文存，App 显示成带标签的用户气泡。
        // Fork: Node's part is `withConversationQuotes(displayInput)`: the display input, then the intent's block.
        let typed_text = typed(text);
        let shown = match intent {
            Some(intent) if typed_text.len() != text.len() => {
                intent.compose(&display_input(&typed_text))
            }
            _ => display_input(text),
        };
        let model = (shown != *text).then_some(*text);
        let part = records::user_text_part(
            part_id(ctx.now, &(ctx.uuid)()),
            (ctx.session, id),
            (&shown, model),
            (created, created),
        );
        messages::save_part(ctx.conn, &part, ctx.now as i64).storage()?;
    }
    for block in media {
        let owner = (ctx.session, id);
        let part = match block {
            ContentBlock::File { file } => rust_cli_node_records::attached_file::part(
                part_id(ctx.now, &(ctx.uuid)()),
                owner,
                file,
            ),
            ContentBlock::Image { source, .. } => {
                crate::tool_content::file_part(part_id(ctx.now, &(ctx.uuid)()), owner, source)
            }
            _ => continue,
        };
        messages::save_part(ctx.conn, &part, ctx.now as i64).storage()?;
    }
    // Fork: the title seed is the typed text without its quotes (Node titles the display input); the part keeps them,
    // as Node's text part does, so either runtime sends them to the model.
    let typed: Vec<String> = texts.iter().map(|text| typed(text)).collect();
    first_input_title(ctx.conn, ctx.session, &typed.join("\n"), ctx.now as i64)?;
    Ok(())
}

/// The first input's title over the `default` placeholder (kernel-api `title::first_input`, Node
/// `titleFromInput(sanitizeTitleSeed(input))`); a later input, a generated or a custom title is kept. The user message
/// commit and, fork, the admission of a session's input (Node `ensureSessionPersistedForExternalActivity`, before its
/// `UserPromptSubmit` hooks) both write it here. The title it wrote, `None` when the row kept its title.
pub(crate) fn first_input_title(
    conn: &rusqlite::Connection,
    session: &str,
    text: &str,
    now: i64,
) -> Result<Option<String>, StoreError> {
    // 用户调用 skill 的输入是命令标签：临时标题按用户输入的样子（`/<名字> <参数>`，ext.md §2.7）。
    // Fork: an input without text keeps the `default` placeholder for a later real input (Node `persistSession`).
    let (title, source) = rust_cli_kernel_api::title::first_input(text);
    let source = match source {
        rust_cli_kernel_api::title::Source::FirstInput => "first_input",
        _ => "default",
    };
    let update = sessions::Update {
        id: session.to_owned(),
        title: Some(title.clone()),
        expected_title_sources: vec!["default".to_owned()],
        title_source: Some(source.to_owned()),
        ..Default::default()
    };
    let written = sessions::update(conn, &update, now).storage()?;
    Ok((written > 0).then_some(title))
}

/// Node 流式请求没有收到停止原因时的 `finishReason`。
const UNKNOWN_FINISH: &str = "unknown";

/// Anthropic `stop_reason` → AI SDK 的 `finishReason`（Node 存的值）。
pub fn finish_reason(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn | StopReason::StopSequence | StopReason::PauseTurn => "stop",
        // 窗口用满照 AI SDK 的 `mapAnthropicStopReason` 写 `length`（provider-errors.md §2.5，F113）。
        StopReason::MaxTokens | StopReason::ModelContextWindowExceeded => "length",
        StopReason::ToolUse => "tool-calls",
        StopReason::Refusal => "content-filter",
        StopReason::Unknown => "other",
    }
}

/// Anthropic `usage` → Node 归一化用量（AI SDK：输入含缓存读写，`total` = 输入 + 输出）→
/// `toTokenUsageInfo`。没有用量时是 Node `emptyTokenUsageInfo`。
fn tokens(usage: Option<&rust_cli_kernel_api::message::Usage>) -> Value {
    let Some(usage) = usage else {
        return records::tokens(None);
    };
    let input = usage
        .input_tokens
        .saturating_add(usage.cache_creation_input_tokens)
        .saturating_add(usage.cache_read_input_tokens);
    records::tokens(Some(&json!({
        "inputTokens": input,
        "outputTokens": usage.output_tokens,
        "totalTokens": input.saturating_add(usage.output_tokens),
        "cacheReadTokens": usage.cache_read_input_tokens,
        "cacheWriteTokens": usage.cache_creation_input_tokens,
    })))
}

/// 一个模型步骤的 assistant（Node `turn-model-step` → `turn-stop` 的最终状态）：已完成的消息，
/// 以及 `step-start`、每个推理块一个 reasoning part、一个 text part（全部文本块拼接）、每个 tool_use
/// 一个 pending 的 tool part（§4.6）、`step-finish`。
fn append_assistant(ctx: &Commit<'_>, assistant: &AssistantMessage) -> Result<(), StoreError> {
    for block in &assistant.content {
        match block {
            ContentBlock::Text { .. }
            | ContentBlock::Thinking { .. }
            | ContentBlock::RedactedThinking { .. }
            | ContentBlock::ToolUse { .. }
            | ContentBlock::ExternalTool(_) => {}
            other => {
                return Err(unsupported(&format!(
                    "assistant {} block",
                    block_kind(other)
                )));
            }
        }
    }
    let row = sessions::get(ctx.conn, ctx.session)
        .storage()?
        .ok_or_else(|| storage(format!("session {} disappeared", ctx.session)))?;
    let (parent, turn) = ctx
        .current_user()?
        .ok_or_else(|| storage("an assistant message needs a stored user message first"))?;
    let selection = state::selection(ctx.conn, ctx.session).storage()?;
    // Node `persistAssistantMessage(…, model)`：modelId / providerId 是这次请求用的目录模型（同批的
    // `ModelCalled`），没有请求时是会话当前的选择。修复线 F2：以前 modelId 取响应里的模型名（可能为空、带日期或是
    // 网关别名），App 的稳定 fork 会按它选中目录外的模型。
    let requested = ctx.batch.iter().find_map(|fact| match fact {
        Fact::ModelCalled { call } if call.message == assistant.id => Some(&call.selection),
        _ => None,
    });
    let current = |key: &str| selection.as_ref().and_then(|s| s[key].as_str());
    let provider = requested
        .map(|s| s.provider.as_str())
        .or_else(|| current("providerId"))
        .unwrap_or("");
    let model = requested
        .map(|s| s.model.as_str())
        .or_else(|| current("modelId"))
        .unwrap_or(&assistant.model);
    let execution = state::execution(ctx.conn, &row)
        .storage()?
        .unwrap_or_default();
    let id = assistant.id.as_str();
    let created = created_at(id, ctx.now);
    let tokens = tokens(assistant.usage.as_ref());
    // Node 总写 `finish` 与 step-finish 的 `reason`（App 协议的 step-finish `reason` 是必填的 string）。流式中被
    // 中断时没有停止原因，按 Node 流式请求的缺省值 `unknown` 写（model.ts 的 `finishReason`），读回 Unknown。
    // 修复线 F2：以前不写这两个键，App 的 strict schema 拒收，打不开会话。
    let finish = assistant.stop_reason.map_or(UNKNOWN_FINISH, finish_reason);
    let info = records::assistant_message(&Assistant {
        id,
        session: ctx.session,
        parent: &parent,
        created,
        completed: ctx.now,
        provider,
        model,
        mode: &execution.mode,
        plan: execution.plan,
        directory: &row.directory,
        tokens: tokens.clone(),
        finish,
        turn: turn.as_deref(),
        // 续写占位（工作线 F77）：落库后 App 不显示它，Node 与本工程续写时照常发给模型（§4.2.1）。
        model_only: assistant.is_resume_sentinel(),
    });
    messages::save_message(ctx.conn, &info, ctx.now as i64).storage()?;
    let owner = (ctx.session, id);
    let span = (created, ctx.now);
    let mut parts = vec![records::step_start_part(
        part_id(ctx.now, &(ctx.uuid)()),
        owner,
    )];
    for block in &assistant.content {
        let (text, metadata) = match block {
            ContentBlock::Thinking {
                thinking,
                signature,
                openai,
            } => (thinking.as_str(), reasoning_metadata(signature, openai)),
            ContentBlock::RedactedThinking { data } => {
                ("", Some(json!({"anthropic": {"redactedData": data}})))
            }
            _ => continue,
        };
        // Node `hasAssistantReasoningContent`：没有文本也没有 providerOptions 的推理块不写。
        if text.is_empty() && metadata.is_none() {
            continue;
        }
        let part_id = part_id(ctx.now, &(ctx.uuid)());
        parts.push(records::reasoning_part(
            part_id, owner, text, metadata, span,
        ));
    }
    // Node 每个步骤只写一个 text part：AI SDK 的 `text` 是全部文本块直接拼接。
    let text: String = assistant
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    if !text.is_empty() {
        let part_id = part_id(ctx.now, &(ctx.uuid)());
        parts.push(records::text_part(part_id, owner, &text, span));
    }
    let calls = assistant.content.iter().filter_map(|block| match block {
        ContentBlock::ToolUse { id, name, input } => Some((id, name.as_str(), input)),
        _ => None,
    });
    for (index, call) in calls.enumerate() {
        let part_id = part_id(ctx.now, &(ctx.uuid)());
        parts.push(tool_parts::pending(part_id, owner, index, call));
    }
    // Fork: ACP rows after the text, as Node persists them in the turn's assistant message.
    for block in &assistant.content {
        if let ContentBlock::ExternalTool(row) = block {
            let part_id = part_id(ctx.now, &(ctx.uuid)());
            parts.push(rust_cli_node_records::external_tools::part(
                part_id, owner, row, span,
            ));
        }
    }
    parts.push(records::step_finish_part(
        part_id(ctx.now, &(ctx.uuid)()),
        owner,
        finish,
        tokens,
    ));
    for part in &parts {
        messages::save_part(ctx.conn, part, ctx.now as i64).storage()?;
    }
    Ok(())
}

/// 命令标签还原成用户输入（kernel-api `user_command::display`），其余原样。Fork: attachment reminders stay in
/// `metadata.modelInput`, not in the bubble.
fn display_input(text: &str) -> String {
    rust_cli_kernel_api::title::shown_input(text)
}

/// The reasoning part's `metadata`: Node stores the AI SDK `providerMetadata` of the part, `anthropic.signature` or
/// (fork, specs/fork-rust-responses-reasoning-replay.md rule 2) `openai.itemId` / `openai.reasoningEncryptedContent`.
fn reasoning_metadata(
    signature: &Option<String>,
    openai: &Option<Box<rust_cli_kernel_api::message::OpenAiReasoning>>,
) -> Option<serde_json::Value> {
    let mut metadata = serde_json::Map::new();
    if let Some(signature) = signature {
        metadata.insert("anthropic".into(), json!({"signature": signature}));
    }
    if let Some(item) = openai {
        metadata.insert(
            "openai".into(),
            json!({"itemId": item.item_id, "reasoningEncryptedContent": item.encrypted_content}),
        );
    }
    (!metadata.is_empty()).then_some(serde_json::Value::Object(metadata))
}
