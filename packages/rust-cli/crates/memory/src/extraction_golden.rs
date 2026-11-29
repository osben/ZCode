//! Test support: the goldens `scripts/rust-cli/project-memory-extraction-goldens.ts` wrote from Node's real code, and the
//! neutral message form they use.

use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::message::{
    AssistantMessage, AttachmentMessage, ContentBlock, Message, SystemMessage, UserMessage,
    UserOrigin,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::extraction_prompt::ManifestEntry;

#[derive(Debug, Deserialize)]
pub(crate) struct Golden {
    #[serde(rename = "promptCases")]
    pub(crate) prompt_cases: Vec<PromptCase>,
    pub(crate) eligibility: Vec<EligibilityCase>,
    #[serde(rename = "sharedConversation")]
    pub(crate) shared_conversation: Vec<Neutral>,
    #[serde(rename = "schedulerCases")]
    pub(crate) scheduler_cases: Vec<SchedulerCase>,
    #[serde(rename = "manifestCases")]
    pub(crate) manifest_cases: Vec<ManifestCase>,
    #[serde(rename = "requestShapes")]
    pub(crate) request_shapes: Vec<Value>,
}

pub(crate) fn golden() -> Golden {
    let text = include_str!("../tests/golden/project-memory-extraction.json");
    serde_json::from_str(text).expect("the extraction golden parses")
}

#[derive(Debug, Deserialize)]
pub(crate) struct GoldenEntry {
    pub(crate) filename: String,
    #[serde(rename = "mtimeMs")]
    pub(crate) mtime_ms: i64,
    pub(crate) description: Option<String>,
    #[serde(rename = "type")]
    pub(crate) kind: Option<String>,
}

impl GoldenEntry {
    pub(crate) fn entry(&self) -> ManifestEntry {
        ManifestEntry {
            filename: self.filename.clone(),
            mtime_ms: self.mtime_ms,
            description: self.description.clone().filter(|text| !text.is_empty()),
            kind: self.kind.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct PromptCase {
    pub(crate) name: String,
    pub(crate) manifest: Vec<GoldenEntry>,
    #[serde(rename = "messageCount")]
    pub(crate) message_count: usize,
    #[serde(rename = "override")]
    pub(crate) override_body: Option<String>,
    pub(crate) expected: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct EligibilityCase {
    pub(crate) name: String,
    pub(crate) cursor: Option<String>,
    pub(crate) messages: Vec<Neutral>,
    pub(crate) expected: Expected,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Expected {
    pub(crate) decision: String,
    #[serde(rename = "messageCount")]
    pub(crate) message_count: usize,
    pub(crate) reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Neutral {
    pub(crate) id: String,
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) texts: Vec<String>,
    #[serde(default)]
    pub(crate) synthetic: bool,
    #[serde(default, rename = "modelOnly")]
    pub(crate) model_only: bool,
    #[serde(default)]
    pub(crate) tools: Vec<NeutralTool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct NeutralTool {
    pub(crate) tool: String,
    pub(crate) file_path: String,
}

impl Neutral {
    /// The Rust message the neutral one stands for: a human message with one text block per part, a Meta message for
    /// synthetic or model-only text, an attachment for a hidden record, `Interrupted` for the interrupt marker.
    pub(crate) fn message(&self) -> Message {
        let id = MessageId::new(self.id.clone());
        match self.kind.as_str() {
            "assistant" => Message::Assistant(AssistantMessage {
                id,
                content: self
                    .tools
                    .iter()
                    .enumerate()
                    .map(|(index, tool)| ContentBlock::ToolUse {
                        id: rust_cli_kernel_api::ids::ToolUseId::new(format!(
                            "{}-{index}",
                            self.id
                        )),
                        name: tool.tool.clone(),
                        input: json!({ "file_path": tool.file_path }),
                    })
                    .collect(),
                model: "m".to_owned(),
                stop_reason: None,
                usage: None,
            }),
            "hidden" => Message::Attachment(AttachmentMessage {
                id,
                source: "environment".to_owned(),
                text: "<system-reminder>environment</system-reminder>".to_owned(),
                data: Value::Null,
            }),
            "interrupt" => Message::System(SystemMessage::Interrupted { id }),
            _ => Message::User(UserMessage {
                id,
                content: self
                    .texts
                    .iter()
                    .map(|text| ContentBlock::Text { text: text.clone() })
                    .collect(),
                origin: if self.synthetic || self.model_only {
                    UserOrigin::Meta {
                        source: rust_cli_kernel_api::hooks::queued_command::TASK_NOTIFICATION
                            .to_owned(),
                    }
                } else {
                    UserOrigin::Human
                },
                intent: None,
                stall_execution: None,
                workflow_meta: None,
                epilogue_start: None,
            }),
        }
    }
}

pub(crate) fn messages(neutral: &[Neutral]) -> Vec<Message> {
    neutral.iter().map(Neutral::message).collect()
}

#[derive(Debug, Deserialize)]
pub(crate) struct SchedulerCase {
    pub(crate) name: String,
    pub(crate) ops: Vec<SchedulerOp>,
    pub(crate) started: Vec<Started>,
    pub(crate) steps: Vec<Step>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SchedulerOp {
    pub(crate) op: String,
    pub(crate) upto: Option<usize>,
    pub(crate) exec: Option<usize>,
    pub(crate) status: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Started {
    pub(crate) boundary: String,
    #[serde(rename = "messageCount")]
    pub(crate) message_count: usize,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) started: usize,
    pub(crate) cursor: Option<String>,
    #[serde(rename = "hasPendingWork")]
    pub(crate) has_pending_work: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ManifestCase {
    pub(crate) name: String,
    #[serde(rename = "scanRoot")]
    pub(crate) scan_root: Option<String>,
    pub(crate) files: Vec<ManifestFile>,
    pub(crate) expected: Vec<GoldenEntry>,
    pub(crate) formatted: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ManifestFile {
    pub(crate) path: String,
    pub(crate) content: Option<String>,
    #[serde(rename = "mtimeMs")]
    pub(crate) mtime_ms: i64,
    #[serde(rename = "symlinkTo")]
    pub(crate) symlink_to: Option<String>,
}
