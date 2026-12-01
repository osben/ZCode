//! 结果预算与落盘（tools-files.md §5）。
//!
//! 工具结果的文本超过阈值（工具声明的上限与 50000 取小）时，整份内容经 [`ArtifactStore`] 落盘，
//! 交给模型的是 `<persisted-output>` 预览：落盘位置、原大小与前 2KB。结果为空时换成
//! `(<工具名> completed with no output)`。含图片的结果不落盘。落盘与预览只经 kernel-api 的
//! [`persisted_output`]（hook 的大输出走同一入口，hooks.md §4.5）。
//!
//! 落盘位置不是本机路径，而是 `zcode-artifact://<会话>/<artifact>`
//! （云端也能用）；Read 能读这种地址（tools-files.md §5）。

use rust_cli_base::proto::mime;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::message::ToolResultContent;
use rust_cli_kernel_api::persisted_output;
use rust_cli_kernel_api::store::ArtifactStore;
use rust_cli_kernel_api::tool::ToolOutput;
use serde_json::{Value, json};

use crate::common::utf16_len;

pub use rust_cli_kernel_api::persisted_output::ARTIFACT_SCHEME;
pub(crate) use rust_cli_kernel_api::persisted_output::{message as persisted_message, preview};

/// 所有工具共用的上限。
const DEFAULT_MAX_CHARS: usize = 50_000;

fn texts(output: &ToolOutput) -> Option<Vec<&str>> {
    output
        .content
        .iter()
        .map(|block| match block {
            ToolResultContent::Text { text } => Some(text.as_str()),
            ToolResultContent::Image { .. }
            | ToolResultContent::Document { .. }
            | ToolResultContent::ToolReference { .. } => None,
        })
        .collect()
}

/// A tool's result budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// `max_result_size_chars`: UTF-16 units, capped at the shared 50 000.
    Chars(usize),
    /// Fork: `result_budget_bytes`, a Node byte budget: UTF-8 bytes, no cap, Node's generic envelope.
    Bytes(usize),
    /// Fork: `result_budget_truncate_bytes`, a Node byte budget with the truncate strategy: an oversized result is
    /// head-cut to the budget with Node's suffix and nothing is persisted.
    Truncate(usize),
}

impl Limit {
    pub fn of(tool: &dyn rust_cli_kernel_api::tool::Tool) -> Option<Self> {
        tool.result_budget_truncate_bytes()
            .map(Self::Truncate)
            .or_else(|| tool.result_budget_bytes().map(Self::Bytes))
            .or_else(|| tool.max_result_size_chars().map(Self::Chars))
    }
}

/// 按预算处理一个成功的工具结果。`declared` 是工具的预算（[`Limit::of`]，None 不落盘）。
pub async fn apply(
    output: ToolOutput,
    tool: &str,
    declared: Option<Limit>,
    session: &SessionId,
    artifacts: &dyn ArtifactStore,
) -> ToolOutput {
    apply_located(output, tool, declared, session, artifacts)
        .await
        .0
}

/// [`apply`] that also names the artifact it persisted (the `zcode-artifact://` URI), for the PostToolUse hook's
/// `artifactRefs` (Node's budget artifact, `result-serialization.ts` `resolvedArtifactPath`).
pub async fn apply_located(
    output: ToolOutput,
    tool: &str,
    declared: Option<Limit>,
    session: &SessionId,
    artifacts: &dyn ArtifactStore,
) -> (ToolOutput, Option<String>) {
    let Some(parts) = texts(&output) else {
        return (output, None);
    };
    if parts.iter().all(|part| part.trim().is_empty()) {
        let placeholder = ToolOutput {
            content: vec![ToolResultContent::Text {
                text: format!("({tool} completed with no output)"),
            }],
            ..output
        };
        return (placeholder, None);
    }
    let Some(declared) = declared else {
        return (output, None);
    };
    let within = match declared {
        Limit::Chars(limit) => {
            parts.iter().map(|part| utf16_len(part)).sum::<usize>() <= limit.min(DEFAULT_MAX_CHARS)
        }
        Limit::Bytes(limit) | Limit::Truncate(limit) => {
            parts.iter().map(|part| part.len()).sum::<usize>() <= limit
        }
    };
    if within {
        return (output, None);
    }
    // Node `serializeToolResult` with strategy truncate: the cut is kept inline, nothing is persisted.
    if let Limit::Truncate(limit) = declared {
        let cut = ToolOutput {
            content: vec![ToolResultContent::Text {
                text: truncate_to_budget(&parts, limit, "truncate"),
            }],
            ..output
        };
        return (cut, None);
    }
    // 单段文本存原文；多段存 JSON（`JSON.stringify(blocks, null, 2)` 的写法）。
    let (body, media_type) = match parts.as_slice() {
        [only] => ((*only).to_owned(), mime::TEXT_PLAIN),
        many => {
            let blocks: Vec<Value> = many
                .iter()
                .map(|text| json!({"type": "text", "text": text}))
                .collect();
            let text = serde_json::to_string_pretty(&blocks).unwrap_or_default();
            (text, mime::JSON)
        }
    };
    let persisted = match declared {
        Limit::Chars(_) => {
            persisted_output::persist_located(artifacts, session, &body, media_type).await
        }
        Limit::Bytes(_) => {
            persisted_output::persist_generic_located(artifacts, session, &body, media_type).await
        }
        // Returned above: a truncate budget never persists.
        Limit::Truncate(_) => return (output, None),
    };
    let (text, location) = match (persisted, declared) {
        (Ok((text, location)), _) => (text, Some(location)),
        // Node `serializeToolResult`: a byte budget that cannot persist falls back to its head truncation.
        (Err(_), Limit::Bytes(limit)) => (truncate_to_budget(&parts, limit, "artifact"), None),
        // 存不下时原样返回。
        (Err(_), Limit::Chars(_) | Limit::Truncate(_)) => return (output, None),
    };
    let persisted = ToolOutput {
        content: vec![ToolResultContent::Text { text }],
        ..output
    };
    (persisted, location)
}

/// Node `fitContentWithSuffix(content, maxModelBytes, suffix, "head")` over `modelMessageContentToText` (the non-empty
/// text blocks joined by a blank line), with the `resultBudget` suffix of `strategy` (`artifact` when the persist failed,
/// `truncate` for a truncate budget; neither carries an artifactPath).
fn truncate_to_budget(parts: &[&str], limit: usize, strategy: &str) -> String {
    let content = parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n\n");
    let suffix = format!(
        "\n\n[Tool output truncated by resultBudget: originalBytes={}, maxModelBytes={limit}, strategy={strategy}]",
        content.len()
    );
    if limit == 0 {
        return String::new();
    }
    let suffix = head_within(&suffix, limit);
    let remaining = limit - suffix.len();
    if remaining == 0 {
        return suffix.to_owned();
    }
    format!("{}{suffix}", head_within(&content, remaining))
}

/// The longest prefix of whole code points within `limit` UTF-8 bytes.
fn head_within(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
#[path = "budget_tests.rs"]
mod tests;
