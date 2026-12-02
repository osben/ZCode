//! Node 记录 → 内核消息（docs/specs/rust-cli/node-store.md §5）。
//!
//! 规则取自 Node `hydrateMessageHistoryFromSession` 的文本子集（复制来源
//! `apps/zcode-cli-rust/crates/domain/src/node_history/hydrate.rs`）：
//! - 本工程写的合成消息（attachment、meta、中断）按 `metadata.rustCli` 还原（[`crate::notices`]）；
//! - user：未忽略的非合成 text part，`metadata.modelInput` 优先；压缩摘要（`summary`）连合成 part
//!   一起读；Node 自己的提醒（只有合成 part）、未接入的共享上下文跳过。
//! - assistant：reasoning part → thinking 块（`metadata.anthropic.signature` / `redactedData`），
//!   未忽略的非空 text part → text 块，tool part → tool_use 块；没有任何块时跳过。已结束的 tool part
//!   拆成工具结果消息（[`crate::tool_parts`]），排在位置键那一行之后，没有位置键时紧跟 assistant；Node 写的（没有本工程
//!   标记的）未结调用在内存里补 Node 的中断结果，按声明顺序夹在 Node 写的结果中间（工作线 F86、F88）。续写占位还原成内核
//!   的占位（`is_placeholder`）。
//! - 文件、agent、时间线等 part 不读。
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::message::{
    AssistantMessage, ContentBlock, Message, NO_RESPONSE_REQUESTED, OpenAiReasoning,
    ReasoningOrigin, SYNTHETIC_MODEL, StopReason, ToolResultContent, Usage, UserMessage,
    UserOrigin,
};
use serde_json::Value;

use crate::branch::truthy;
use crate::row::WithParts;
use crate::tool_parts;

pub fn hydrate(active: &[Cow<'_, WithParts>]) -> Vec<Message> {
    let mut out = Vec::with_capacity(active.len());
    // 等着排在某一行之后的结果（位置键，node-store.md §4.6）；还没走到的行才能等。
    let ahead: HashSet<&str> = active.iter().map(|record| record.id()).collect();
    let mut waiting: HashMap<String, Vec<Message>> = HashMap::new();
    let mut passed: HashSet<&str> = HashSet::new();
    let mut boundaries = boundaries(active);
    for record in active {
        passed.insert(record.id());
        // 压缩边界（docs/specs/rust-cli/compact.md §6）：在摘要之前，摘要声明的前置公告（`compactLeadingMessageIds`）
        // 之前，与 live 的 `[边界, 前置公告, 摘要]` 同序。
        out.extend(boundaries.remove(record.id()));
        match record.info["role"].as_str() {
            Some("user") => {
                out.extend(crate::notices::hydrate(record).or_else(|| user(record)));
            }
            Some("assistant") => {
                let tools = tool_parts::selected(&record.parts);
                out.extend(assistant(record, &tools));
                let id = MessageId::new(record.id());
                for (after, result) in tool_parts::results(&id, &tools) {
                    match after {
                        Some(row)
                            if ahead.contains(row.as_str()) && !passed.contains(row.as_str()) =>
                        {
                            waiting.entry(row).or_default().push(result);
                        }
                        _ => out.push(result),
                    }
                }
            }
            _ => {}
        }
        out.extend(waiting.remove(record.id()).unwrap_or_default());
    }
    out
}

/// Each summary's boundary, keyed by the row it goes before: the first announcement the summary declares, else the
/// summary itself.
fn boundaries<'a>(active: &'a [Cow<'_, WithParts>]) -> HashMap<&'a str, Message> {
    let mut out = HashMap::new();
    for (at, record) in active.iter().enumerate() {
        if record.info["role"] != "user" || !truthy(record.info.get("summary")) {
            continue;
        }
        let Some(boundary) = crate::compaction::hydrate_boundary(&record.parts, record.id()) else {
            continue;
        };
        let declared = crate::compaction::leading_ids(&record.parts);
        let first = active[..at]
            .iter()
            .find(|row| declared.contains(&row.id()))
            .map_or(record.id(), |row| row.id());
        out.insert(first, boundary);
    }
    out
}

fn visible_text(part: &Value) -> bool {
    part["type"] == "text" && part["ignored"] != true
}

/// Node `textPartToProviderText` 的非合成分支：`/init` 与自定义命令的模型输入在 `metadata.modelInput`。
fn provider_text(part: &Value) -> &str {
    if part["synthetic"] != true
        && let Some(input) = part["metadata"]["modelInput"].as_str()
    {
        return input;
    }
    part["text"].as_str().unwrap_or("")
}

fn user(record: &WithParts) -> Option<Message> {
    let info = &record.info;
    let shared = &info["metadata"]["sharedContextStatus"];
    let share = info["source"] == "shared_context";
    if share && !shared.is_null() && *shared != "attached" {
        // 共享上下文在首次发送前只是候选，不能提前进入模型上下文。
        return None;
    }
    let summary = truthy(info.get("summary"));
    // Node names an unnamed attachment by its place among the message's file parts.
    let mut file_index = 0;
    let content: Vec<ContentBlock> = record
        .parts
        .iter()
        .filter_map(|part| {
            // 人类输入的图片（Node `file` part，tui-input.md §3.2）按 part 的顺序读回；其他附件与读不出的
            // 图片仍然不读（node-store.md §5）。
            if part["type"] == "file" {
                // Fork: an App attachment is read back whole, for its reminders and chip.
                let index = file_index;
                file_index += 1;
                if !summary && let Some(file) = crate::attached_file::from_part(part, index) {
                    return Some(ContentBlock::File { file });
                }
                return match crate::tool_content::from_file_part(part) {
                    ToolResultContent::Image { source } if !summary => {
                        Some(ContentBlock::Image { source, name: None })
                    }
                    _ => None,
                };
            }
            if !(visible_text(part) && (summary || part["synthetic"] != true)) {
                return None;
            }
            let text = provider_text(part);
            (!text.is_empty()).then(|| ContentBlock::Text {
                text: text.to_owned(),
            })
        })
        .collect();
    let has_content = content.iter().any(|block| match block {
        ContentBlock::Text { text } => !rust_cli_base::js::string::trim(text).is_empty(),
        _ => true,
    });
    if !has_content {
        return None;
    }
    Some(Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        // Fork (9.62, DWT-03): the turn's stored epilogue boundary (Node `epilogueStartOfMessage`: a non-negative
        // integer, any other shape is absent), so a cold row folds the engine text like the live one.
        epilogue_start: (!summary).then(|| epilogue_start_of(info)).flatten(),
        // Fork: an App input's typed text and quotes (Node `inputIntentOfMessage`).
        intent: (!summary)
            .then(|| crate::input_intent::of_message(info))
            .flatten()
            .map(Box::new),
        id: MessageId::new(record.id()),
        content,
        origin: if summary {
            UserOrigin::CompactSummary
        } else if share {
            // Fork: Node hides the attached context (`uiVisibility: "hidden"`): the rows draw only typed inputs, so it
            // is a model-only message here, never a user bubble.
            UserOrigin::Meta {
                source: rust_cli_kernel_api::shared_context::SOURCE.to_owned(),
            }
        } else {
            UserOrigin::Human
        },
    }))
}

/// Node `epilogueStartOfMessage`: `metadata.epilogueStart` when it is a non-negative integer.
fn epilogue_start_of(info: &Value) -> Option<usize> {
    info["metadata"]["epilogueStart"]
        .as_u64()
        .and_then(|start| usize::try_from(start).ok())
}

fn thinking(part: &Value, info: &Value) -> ContentBlock {
    let anthropic = &part["metadata"]["anthropic"];
    if let Some(data) = anthropic["redactedData"].as_str() {
        return ContentBlock::RedactedThinking {
            data: data.to_owned(),
        };
    }
    ContentBlock::Thinking {
        thinking: part["text"].as_str().unwrap_or("").to_owned(),
        signature: anthropic["signature"].as_str().map(str::to_owned),
        openai: openai_reasoning(part, info),
    }
}

/// Fork: the OpenAI Responses reasoning item of a reasoning part (`metadata.openai.itemId`, non-empty, and
/// `reasoningEncryptedContent`), bound to the record's provider and model (specs/fork-rust-responses-reasoning-replay.md
/// rule 2).
fn openai_reasoning(part: &Value, info: &Value) -> Option<Box<OpenAiReasoning>> {
    let openai = &part["metadata"]["openai"];
    let item_id = openai["itemId"].as_str().filter(|id| !id.is_empty())?;
    let origin = match (info["providerId"].as_str(), info["modelId"].as_str()) {
        (Some(provider), Some(model)) if !provider.is_empty() && !model.is_empty() => {
            Some(ReasoningOrigin {
                provider: provider.to_owned(),
                model: model.to_owned(),
            })
        }
        _ => None,
    };
    Some(Box::new(OpenAiReasoning {
        item_id: item_id.to_owned(),
        encrypted_content: openai["reasoningEncryptedContent"]
            .as_str()
            .map(str::to_owned),
        origin,
    }))
}

/// assistant：推理与文本块按 part 顺序，tool_use 块排在后面（Node `addAssistant` 把工具调用单独放在
/// 文本之后）。
fn assistant(record: &WithParts, tools: &[&Value]) -> Option<Message> {
    let mut content: Vec<ContentBlock> = record
        .parts
        .iter()
        .filter_map(|part| match part["type"].as_str() {
            Some("reasoning") => Some(thinking(part, &record.info)),
            // Fork: ACP rows in part order (specs/fork-rust-agent-parity.md "ACP external agents", rule 5).
            Some("tool") if crate::external_tools::is_external(part) => {
                Some(crate::external_tools::block(part))
            }
            Some("text") if visible_text(part) => part["text"]
                .as_str()
                .filter(|text| !text.is_empty())
                .map(|text| ContentBlock::Text {
                    text: text.to_owned(),
                }),
            _ => None,
        })
        .collect();
    content.extend(tools.iter().map(|part| tool_parts::tool_use(part)));
    if content.is_empty() {
        return None;
    }
    let info = &record.info;
    if is_placeholder(info, &content) {
        return Some(Message::Assistant(AssistantMessage {
            id: MessageId::new(record.id()),
            content,
            model: SYNTHETIC_MODEL.to_owned(),
            stop_reason: Some(StopReason::StopSequence),
            usage: None,
        }));
    }
    Some(Message::Assistant(AssistantMessage {
        id: MessageId::new(record.id()),
        content,
        model: info["modelId"].as_str().unwrap_or("").to_owned(),
        stop_reason: info["finish"].as_str().map(stop_reason),
        usage: usage(&info["tokens"]),
    }))
}

/// 续写占位（node-store.md §4.2.1，工作线 F77）：只给模型看的 assistant，唯一的块是 `No response requested.`。
/// 别的只给模型看的 assistant（Node 副屏继承的历史）照常是回复。
fn is_placeholder(info: &Value, content: &[ContentBlock]) -> bool {
    let semantics = &info["semantics"];
    semantics["uiVisibility"] == "hidden"
        && semantics["providerVisibility"] == "visible"
        && matches!(content, [ContentBlock::Text { text }] if text == NO_RESPONSE_REQUESTED)
}

/// AI SDK `finishReason` → Anthropic `stop_reason`（`stop` 读回 end_turn，见 spec 的已知差异）。
fn stop_reason(finish: &str) -> StopReason {
    match finish {
        "stop" => StopReason::EndTurn,
        "length" => StopReason::MaxTokens,
        "tool-calls" => StopReason::ToolUse,
        "content-filter" => StopReason::Refusal,
        _ => StopReason::Unknown,
    }
}

/// Node `tokens` → Anthropic `usage`：`input` 含缓存读写，拆回不含缓存的 `input_tokens`。全为 0
/// （Node `emptyTokenUsageInfo`）时没有用量。
fn usage(tokens: &Value) -> Option<Usage> {
    let count = |value: &Value| value.as_u64().unwrap_or(0);
    let input = count(&tokens["input"]);
    let read = count(&tokens["cache"]["read"]);
    let write = count(&tokens["cache"]["write"]);
    let output = count(&tokens["output"]);
    if input == 0 && read == 0 && write == 0 && output == 0 {
        return None;
    }
    Some(Usage {
        input_tokens: input.saturating_sub(read.saturating_add(write)),
        output_tokens: output,
        cache_creation_input_tokens: write,
        cache_read_input_tokens: read,
    })
}
