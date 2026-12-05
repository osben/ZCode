//! OpenAI Responses 协议（docs/specs/rust-cli/model.md §10.2）。
//!
//! 请求体与 Node 的 Provider 适配器相同的键序：
//!
//! ```text
//! model, stream, store, include, max_output_tokens, input, tools?, tool_choice?, temperature?
//! ```
//!
//! `store: false`（不在服务端留存）；`include: ["reasoning.encrypted_content"]` 与 Node 一致。system 提示是
//! `input` 的第一项，推理模型（o1 / o3 / o4-mini / gpt-5，`gpt-5-chat` 除外）用 `developer` 角色。

use rust_cli_base::js::json::stringify;
use rust_cli_kernel_api::model::{ModelError, ModelRequest, ToolChoice, ToolDefinition};
use rust_cli_kernel_api::provider::{Credential, ModelEndpoint};
use rust_cli_net::{HeaderValue, HttpRequest};
use serde_json::{Map, Value, json};

use crate::endpoint::responses_url;
use crate::errors::Vendor;
use crate::openai::lower::{Item, Part, Segment, items};
use crate::openai::responses_stream::ResponsesStream;
use crate::patch;
use crate::protocol::{Protocol, StreamDecoder};

pub(crate) struct OpenAiResponses;

impl Protocol for OpenAiResponses {
    fn encode(
        &self,
        endpoint: &ModelEndpoint,
        request: ModelRequest,
        _profile: &crate::profiles::Profile,
    ) -> Result<HttpRequest, ModelError> {
        super::encode(endpoint, request, responses_url, body)
    }

    fn credential_headers(&self, credential: &Credential) -> Vec<(String, HeaderValue)> {
        super::bearer(credential)
    }

    fn decoder(&self, vendor: Vendor) -> Box<dyn StreamDecoder> {
        Box::new(ResponsesStream::new(vendor))
    }
}

/// 编码请求体。消费请求：文本移入请求体，不复制历史。
pub(crate) fn body(
    model: &str,
    request: ModelRequest,
    patches: &[Value],
) -> Result<String, ModelError> {
    let ModelRequest {
        system,
        messages,
        tools,
        tool_choice,
        max_tokens,
        temperature,
        options,
        ..
    } = request;
    // OpenAI SDK `getOpenAILanguageModelCapabilities` 的推理模型判断（决定 system 用 developer 角色）。
    let system_role = if rust_cli_base::models::openai_reasoning_model(model) {
        "developer"
    } else {
        "system"
    };
    let mut input = Vec::new();
    for item in items(system, messages)? {
        lower(item, system_role, &mut input)?;
    }
    let mut body = Map::new();
    body.insert("model".into(), Value::String(model.to_owned()));
    // Fork: the compact summary's non-streaming fallback sends no `stream` key.
    if !options.non_streaming {
        body.insert("stream".into(), Value::Bool(true));
    }
    body.insert("store".into(), Value::Bool(false));
    body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    body.insert("max_output_tokens".into(), Value::from(max_tokens));
    body.insert("input".into(), Value::Array(input));
    if !tools.is_empty() {
        body.insert(
            "tools".into(),
            Value::Array(tools.into_iter().map(tool).collect()),
        );
        let choice = tool_choice.map_or_else(|| Value::String("auto".to_owned()), self::choice);
        body.insert("tool_choice".into(), choice);
    }
    if let Some(temperature) = temperature {
        body.insert("temperature".into(), crate::wire::number(temperature)?);
    }
    let mut body = Value::Object(body);
    patch::apply(&mut body, patches);
    Ok(stringify(&body))
}

fn lower(item: Item, system_role: &str, input: &mut Vec<Value>) -> Result<(), ModelError> {
    match item {
        Item::System(text) => input.push(json!({"role": system_role, "content": text})),
        Item::User(parts) => {
            let content = parts
                .into_iter()
                .map(|part| match part {
                    Part::Text(text) => Ok(json!({"type": "input_text", "text": text})),
                    Part::Image(url) => Ok(json!({"type": "input_image", "image_url": url})),
                    Part::File(url) => Ok(json!({"type": "input_file",
                        "filename": super::PDF_NAME, "file_data": url})),
                    // Fork: Node's `@ai-sdk/openai` Responses converter refuses a video file part
                    // (`UnsupportedFunctionalityError`); only the patched Chat Completions writer sends video.
                    Part::Video(url) => Err(super::lower::invalid(&format!(
                        "file part media type {} is not supported by the Responses API",
                        url.strip_prefix("data:")
                            .and_then(|rest| rest.split(';').next())
                            .unwrap_or("video")
                    ))),
                })
                .collect::<Result<Vec<Value>, ModelError>>()?;
            input.push(json!({"role": "user", "content": content}));
        }
        // 推理项按 item ID 带着密文回放（fork：specs/fork-rust-responses-reasoning-replay.md rules 8 and 9）；没有 item ID
        // 或密文的 thinking 不回放。
        Item::Assistant {
            text,
            calls,
            segments,
            ..
        } => {
            input.extend(replay(segments));
            if !text.is_empty() {
                input.push(json!({
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}],
                }));
            }
            for call in calls {
                input.push(json!({
                    "type": "function_call",
                    "call_id": call.id,
                    "name": call.name,
                    "arguments": call.arguments,
                }));
            }
        }
        Item::ToolResult { call_id, output } => input.push(json!({
            "type": "function_call_output",
            "call_id": call_id,
            "output": output,
        })),
    }
    Ok(())
}

/// Fork: the reasoning items of one assistant message, as `@ai-sdk/openai` 3.0.65 writes them with `store: false`
/// after Node's `toOpenAiResponsesReplayContent` filter (specs/fork-rust-responses-reasoning-replay.md rules 8 and 9).
fn replay(segments: Vec<Segment>) -> Vec<Value> {
    // (item id, summary texts, last non-empty ciphertext), in first-seen order.
    let mut items: Vec<(String, Vec<String>, Option<String>)> = Vec::new();
    for segment in segments {
        // Reasoning with nothing after it in the message has no following output item: a 400 on every later request.
        if !segment.followed {
            continue;
        }
        let Some(item) = segment.item else {
            continue;
        };
        let ciphertext = item.ciphertext().map(str::to_owned);
        let index = match items.iter().position(|(id, ..)| *id == item.item_id) {
            Some(index) => index,
            None => {
                items.push((item.item_id, Vec::new(), None));
                items.len() - 1
            }
        };
        let (_, summary, encrypted) = &mut items[index];
        if !segment.text.is_empty() {
            summary.push(segment.text);
        }
        if ciphertext.is_some() {
            *encrypted = ciphertext;
        }
    }
    items
        .into_iter()
        .filter_map(|(id, summary, encrypted)| {
            let encrypted = encrypted?;
            let summary: Vec<Value> = summary
                .into_iter()
                .map(|text| json!({"type": "summary_text", "text": text}))
                .collect();
            let mut item = Map::new();
            item.insert("type".into(), Value::String("reasoning".to_owned()));
            item.insert("id".into(), Value::String(id));
            item.insert("encrypted_content".into(), Value::String(encrypted));
            item.insert("summary".into(), Value::Array(summary));
            Some(Value::Object(item))
        })
        .collect()
}

fn tool(tool: ToolDefinition) -> Value {
    let mut value = Map::new();
    value.insert("type".into(), Value::String("function".to_owned()));
    value.insert("name".into(), Value::String(tool.name));
    value.insert("description".into(), Value::String(tool.description));
    value.insert("parameters".into(), tool.input_schema);
    value.insert("strict".into(), Value::Bool(false));
    Value::Object(value)
}

fn choice(choice: ToolChoice) -> Value {
    match choice {
        ToolChoice::Auto => Value::String("auto".to_owned()),
        ToolChoice::Any => Value::String("required".to_owned()),
        ToolChoice::None => Value::String("none".to_owned()),
        ToolChoice::Tool { name } => json!({"type": "function", "name": name}),
    }
}

#[cfg(test)]
#[path = "responses_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "responses_replay_tests.rs"]
mod replay_tests;
