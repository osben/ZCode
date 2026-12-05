#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "test: a temporary memory directory prepared with the standard library"
)]
//! Fork (project memory, slice 4): the runtime host of the memory agent, with the real query loop, the memory agent's own pipeline
//! and its gate, over a scripted model. The request shape is checked against the golden of Node's own loop.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt};
use rust_cli_kernel_api::env::{EnvPath, Operations, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, Generation, MachineName, RunId, SessionId};
use rust_cli_kernel_api::memory_agent::{
    ExtractionJob, ExtractionOutcome, ProjectMemoryAgents, UsageSink,
};
use rust_cli_kernel_api::memory_files::MemoryFileRoots;
use rust_cli_kernel_api::message::{
    ContentBlock, Message, ToolResultContent, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::metering::{CallStatus, ModelCall};
use rust_cli_kernel_api::model::{
    ApiContent, ModelError, ModelEvent, ModelPort, ModelRequest, QuerySource, SystemBlock,
};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::provider::{CatalogModel, ModelCatalog, ModelDirectory};
use rust_cli_kernel_api::session_ops::RunView;
use rust_cli_kernel_api::side_request::SideSource;
use rust_cli_kernel_api::testing::{
    FixedContext, ListTools, MemoryStore, NeverCompact, NoHooks, ScriptedModel, SequentialIds,
    UnusedEnvironment, selection, text_response, tool_use_response,
};
use rust_cli_kernel_api::tool::{
    PromptContext, Tool, ToolError, ToolOutput, ToolProgress, ToolUseContext,
};
use rust_cli_query::{QueryLoop, QueryParts};
use rust_cli_tools::ReadFileState;
use rust_cli_tools::file_state::FileState;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

use super::*;

const ROOT: &str = "/storage/memories/project/memory";

/// A tool that counts its calls and answers `ran <name>`.
struct Counting {
    name: &'static str,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for Counting {
    fn name(&self) -> &str {
        self.name
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }

    fn description(&self, _context: &PromptContext) -> String {
        format!("{} test tool", self.name)
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        self.name == "Read"
    }

    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(rust_cli_kernel_api::tool::text(format!(
            "ran {}",
            self.name
        )))
    }
}

pub(crate) fn tools(calls: &Arc<AtomicUsize>, names: &[&'static str]) -> Vec<Arc<dyn Tool>> {
    names
        .iter()
        .map(|name| {
            Arc::new(Counting {
                name,
                calls: calls.clone(),
            }) as Arc<dyn Tool>
        })
        .collect()
}

pub(crate) fn parts(model: Arc<dyn ModelPort>, tools: Vec<Arc<dyn Tool>>) -> QueryParts {
    let env = Arc::new(UnusedEnvironment);
    let ids: Arc<dyn rust_cli_kernel_api::clock::Ids> = Arc::new(SequentialIds::default());
    QueryParts {
        compositions: Default::default(),
        tool_search_modes: None,
        project_memory: None,
        model,
        context: Arc::new(FixedContext(vec![SystemBlock {
            text: "system".to_owned(),
            cache_control: None,
        }])),
        tools: Arc::new(ListTools(tools)),
        executor: Arc::new(rust_cli_kernel_api::testing::DirectExecutor),
        compactor: Arc::new(NeverCompact),
        hooks: Arc::new(NoHooks),
        ids: ids.clone(),
        clock: Arc::new(rust_cli_kernel_api::testing::FixedClock(0)),
        machines: rust_cli_kernel_api::testing::environments(env),
        artifacts: Arc::new(MemoryStore::default()),
        operations: Operations::new(Generation::new("g1"), ids),
        non_interactive: false,
        limits: rust_cli_query::RequestLimits::default(),
    }
}

struct NoRoots;

#[async_trait]
impl MemoryFileRoots for NoRoots {
    async fn root(&self, _session: &SessionId) -> Option<String> {
        None
    }
}

struct Directory(ModelCatalog);

#[async_trait]
impl ModelDirectory for Directory {
    async fn catalog(&self) -> ModelCatalog {
        self.0.clone()
    }
}

#[derive(Default)]
pub(crate) struct Rows(pub(crate) Mutex<Vec<ModelCall>>);

#[async_trait]
impl UsageSink for Rows {
    async fn record(&self, call: ModelCall) {
        self.0.lock().unwrap().push(call);
    }
}

fn agents(
    model: Arc<dyn ModelPort>,
    tools: Vec<Arc<dyn Tool>>,
    directory: Option<Arc<dyn ModelDirectory>>,
    home: Option<PathBuf>,
) -> (MemoryAgents, Arc<ReadFileState>) {
    let read_files = Arc::new(ReadFileState::default());
    let parts = parts(model, tools);
    let environments = parts.machines.clone();
    (
        MemoryAgents {
            query: Arc::new(QueryLoop::new(parts)),
            roots: Arc::new(NoRoots),
            directory,
            read_files: read_files.clone(),
            copies: std::sync::atomic::AtomicU64::new(0),
            incognito: Default::default(),
            home,
            environments,
            dream: None,
        },
        read_files,
    )
}

pub(crate) fn user(id: &str, text: &str) -> Message {
    Message::User(UserMessage {
        id: rust_cli_kernel_api::ids::MessageId::new(id),
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        origin: UserOrigin::Human,
        intent: None,
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
    })
}

pub(crate) fn job(root: &str) -> ExtractionJob {
    ExtractionJob {
        session: SessionId::new("sess_1"),
        run: RunId::new("run_1"),
        root: root.to_owned(),
        history: vec![
            user("m1", "remember that deploys need approval"),
            Message::Assistant(rust_cli_kernel_api::message::AssistantMessage {
                id: rust_cli_kernel_api::ids::MessageId::new("m2"),
                content: vec![ContentBlock::Text {
                    text: "Noted.".to_owned(),
                }],
                model: "m".to_owned(),
                stop_reason: None,
                usage: None,
            }),
        ],
        view: RunView::new(
            PermissionMode::Default,
            WorkspaceRef {
                environment: EnvironmentId::new("local"),
                root: EnvPath::new("/work"),
            },
        ),
        selection: selection(),
        message_count: 2,
        working_directory: "/work".to_owned(),
        read_state: Arc::new(ReadStateCopy::shared(&SessionId::new("sess_1"))),
    }
}

fn card(levels: &[&str], max: u64) -> Arc<dyn ModelDirectory> {
    let found = selection();
    Arc::new(Directory(ModelCatalog {
        revision: 1,
        models: vec![CatalogModel {
            provider: found.provider,
            provider_name: "Fixture".to_owned(),
            model: found.model,
            protocol: rust_cli_kernel_api::provider::WireProtocol::AnthropicMessages,
            reasoning_levels: levels.iter().map(|level| (*level).to_owned()).collect(),
            default_reasoning_level: None,
            context_window: 200_000,
            max_output_tokens: max,
            capabilities: Default::default(),
            connection: None,
            host: None,
        }],
        default: None,
    }))
}

fn tool_results(request: &ModelRequest) -> Vec<(String, String, bool)> {
    request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|content: &ApiContent| match &content.block {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some((
                tool_use_id.as_str().to_owned(),
                match &content[0] {
                    ToolResultContent::Text { text } => text.clone(),
                    _ => String::new(),
                },
                *is_error,
            )),
            _ => None,
        })
        .collect()
}

fn last_text(request: &ModelRequest) -> String {
    let message = request.messages.last().expect("a message");
    message
        .content
        .iter()
        .filter_map(|content| match &content.block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn golden() -> Value {
    let all: Value = serde_json::from_str(include_str!(
        "../../memory/tests/golden/project-memory-extraction.json"
    ))
    .expect("the extraction golden parses");
    all["requestShapes"].clone()
}

/// Node's scripted run: Read and Agent, then Edit, then "Nothing to save.".
fn node_script() -> Vec<Vec<Result<ModelEvent, ModelError>>> {
    let memory_index = format!("{ROOT}/MEMORY.md");
    let mut first = tool_use_response("t1", "Read", &json!({ "file_path": memory_index }));
    // A second block in the same reply, as the golden's parallel calls.
    first.truncate(first.len() - 2);
    first.extend([
        Ok(ModelEvent::BlockStart {
            index: 1,
            block: ContentBlock::ToolUse {
                id: rust_cli_kernel_api::ids::ToolUseId::new("t2"),
                name: "Agent".to_owned(),
                input: json!({}),
            },
        }),
        Ok(ModelEvent::BlockStop { index: 1 }),
        Ok(ModelEvent::MessageDelta {
            stop_reason: Some(rust_cli_kernel_api::message::StopReason::ToolUse),
            usage: Default::default(),
        }),
        Ok(ModelEvent::MessageStop),
    ]);
    vec![
        first,
        tool_use_response("t3", "Edit", &json!({ "file_path": memory_index })),
        text_response(&["Nothing to save."]),
    ]
}

#[tokio::test]
async fn the_request_shape_and_the_tool_results_are_nodes() {
    let shapes = golden();
    for (index, (levels, max)) in [
        (vec!["low", "high"], 32_000),
        (vec!["minimal", "low", "high"], 4_000),
    ]
    .into_iter()
    .enumerate()
    {
        let model = Arc::new(ScriptedModel::new(node_script()));
        let calls = Arc::new(AtomicUsize::new(0));
        let (agents, _files) = agents(
            model.clone(),
            tools(&calls, &["Read", "Write", "Edit", "Agent", "ToolSearch"]),
            Some(card(&levels, max)),
            None,
        );
        let rows = Arc::new(Rows::default());
        let outcome = agents
            .extract(job(ROOT), rows.clone(), CancellationToken::new())
            .await;
        assert_eq!(outcome, ExtractionOutcome::Success);
        let requests = model.requests();
        let shape = &shapes[index];
        assert_eq!(
            requests.len(),
            shape["generateTextCalls"].as_u64().unwrap() as usize
        );
        // Options of the first request: Node's `{reasoningLevel, maxOutputTokens}`.
        let expected = &shape["requests"][0]["options"];
        assert_eq!(
            requests[0].selection.reasoning.as_deref(),
            expected["reasoningLevel"].as_str()
        );
        assert_eq!(
            u64::from(requests[0].max_tokens),
            expected["maxOutputTokens"].as_u64().unwrap()
        );
        // The catalog is Main's without ToolSearch.
        let mut sent: Vec<_> = requests[0]
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect();
        sent.sort();
        let mut named: Vec<String> = shape["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect();
        named.sort();
        assert_eq!(sent, named);
        // The tool results Node's loop appended are the ones sent in the later requests, the denial included.
        for (position, request) in requests.iter().enumerate().skip(1) {
            let golden: Vec<(String, String, bool)> = shape["requests"][position]["toolMessages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["id"].as_str().unwrap().starts_with('t'))
                .map(|message| {
                    (
                        message["id"].as_str().unwrap().to_owned(),
                        message["content"].as_str().unwrap().to_owned(),
                        message["isError"].as_bool().unwrap(),
                    )
                })
                .collect();
            assert_eq!(tool_results(request), golden, "request {position}");
        }
        // Two tools ran (Read, Edit); the Agent call was refused before anything ran.
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let rows = rows.0.lock().unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.status == CallStatus::Completed
            && row.source == QuerySource::Side(SideSource::ProjectMemoryExtract)));
    }
}

#[tokio::test]
async fn every_request_is_non_streaming_unrecorded_and_carries_mains_system_and_the_prompt() {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "Nothing to save.",
    ])]));
    let (agents, _files) = agents(
        model.clone(),
        tools(&Arc::default(), &["Read", "ToolSearch"]),
        None,
        None,
    );
    agents
        .extract(
            job(ROOT),
            Arc::new(Rows::default()),
            CancellationToken::new(),
        )
        .await;
    let request = &model.requests()[0];
    assert!(request.options.non_streaming);
    assert!(request.options.skip_transcript);
    assert_eq!(request.system[0].text, "system");
    assert_eq!(
        request.source,
        QuerySource::Side(SideSource::ProjectMemoryExtract)
    );
    assert_eq!(request.options.session_id, Some(SessionId::new("sess_1")));
    assert_eq!(request.max_tokens, 5_000);
    let prompt = last_text(request);
    assert!(prompt.starts_with(
        "You are now acting as the memory extraction subagent. Analyze the most recent ~2 messages"
    ));
    assert!(!prompt.contains("## Existing memory files"));
    // The history before the prompt is Main's.
    assert!(format!("{:?}", request.messages).contains("remember that deploys need approval"));
}

#[tokio::test]
async fn the_manifest_and_the_override_reach_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("memory");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("database-test-policy.md"),
        "---\ndescription: Use the real database.\nmetadata:\n  type: feedback\n---\nbody\n",
    )
    .unwrap();
    let home = dir.path().join("home");
    let prompts = home.join(".zcode/system-prompt");
    std::fs::create_dir_all(&prompts).unwrap();
    std::fs::write(
        prompts.join("memory-extraction.md"),
        "  Review the last {{messageCount}}.{{existingMemories}}\nKeep it short.\n",
    )
    .unwrap();
    let model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "Nothing to save.",
    ])]));
    let (agents, _files) = agents(
        model.clone(),
        tools(&Arc::default(), &["Read"]),
        None,
        Some(home),
    );
    agents
        .extract(
            job(root.to_str().unwrap()),
            Arc::new(Rows::default()),
            CancellationToken::new(),
        )
        .await;
    let prompt = last_text(&model.requests()[0]);
    assert!(prompt.starts_with(
        "Review the last 2.\n\n## Existing memory files\n\n- [feedback] database-test-policy.md ("
    ));
    assert!(prompt.contains("): Use the real database.\n\n"));
    assert!(prompt.ends_with("Keep it short."));
}

#[tokio::test]
async fn a_failed_request_ends_the_run_with_an_error_and_one_row() {
    let model = Arc::new(ScriptedModel::new(vec![vec![Err(ModelError::Network {
        message: "down".to_owned(),
    })]]));
    let (agents, _files) = agents(model, tools(&Arc::default(), &["Read"]), None, None);
    let rows = Arc::new(Rows::default());
    let outcome = agents
        .extract(job(ROOT), rows.clone(), CancellationToken::new())
        .await;
    assert_eq!(outcome, ExtractionOutcome::Error);
    let rows = rows.0.lock().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, CallStatus::Error);
    assert!(rows[0].error.is_some());
}

/// A model that holds the request until the token is cancelled, as the real one does.
pub(crate) struct Blocked {
    pub(crate) entered: Arc<Notify>,
}

impl ModelPort for Blocked {
    fn stream(
        &self,
        _request: ModelRequest,
        cancel: CancellationToken,
    ) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        let entered = self.entered.clone();
        stream::once(async move {
            entered.notify_one();
            cancel.cancelled().await;
            Err(ModelError::Cancelled)
        })
        .boxed()
    }
}

#[tokio::test]
async fn a_close_during_a_blocked_request_ends_the_run_without_running_a_tool() {
    let entered = Arc::new(Notify::new());
    let model = Arc::new(Blocked {
        entered: entered.clone(),
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let (agents, _files) = agents(model, tools(&calls, &["Read", "Write"]), None, None);
    let cancel = CancellationToken::new();
    let rows = Arc::new(Rows::default());
    let run = agents.extract(job(ROOT), rows.clone(), cancel.clone());
    let driver = async {
        entered.notified().await;
        cancel.cancel();
    };
    let (outcome, ()) = tokio::join!(run, driver);
    assert_eq!(outcome, ExtractionOutcome::Aborted);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let rows = rows.0.lock().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, CallStatus::Cancelled);
}

/// A model that ignores the token: its reply arrives after the close.
struct Late {
    pub(crate) entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl ModelPort for Late {
    fn stream(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        let (entered, release) = (self.entered.clone(), self.release.clone());
        stream::once(async move {
            entered.notify_one();
            release.notified().await;
            stream::iter(tool_use_response(
                "late",
                "Write",
                &json!({ "file_path": format!("{ROOT}/late.md"), "content": "x" }),
            ))
        })
        .flatten()
        .boxed()
    }
}

#[tokio::test]
async fn a_reply_that_arrives_after_the_close_runs_no_tool() {
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let model = Arc::new(Late {
        entered: entered.clone(),
        release: release.clone(),
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let (agents, _files) = agents(model, tools(&calls, &["Read", "Write"]), None, None);
    let cancel = CancellationToken::new();
    let rows = Arc::new(Rows::default());
    let run = agents.extract(job(ROOT), rows.clone(), cancel.clone());
    let driver = async {
        entered.notified().await;
        cancel.cancel();
        release.notify_one();
    };
    let (outcome, ()) = tokio::join!(run, driver);
    assert_eq!(outcome, ExtractionOutcome::Aborted);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the late Write must not run"
    );
    // The request was paid for: its row is written before the abort is looked at.
    assert_eq!(rows.0.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_write_outside_the_root_is_refused_by_the_policy_and_the_gate() {
    let outside = json!({ "file_path": "/etc/hosts.md", "content": "x" });
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("t1", "Write", &outside),
        text_response(&["done"]),
    ]));
    let calls = Arc::new(AtomicUsize::new(0));
    let (agents, _files) = agents(model.clone(), tools(&calls, &["Write"]), None, None);
    agents
        .extract(
            job(ROOT),
            Arc::new(Rows::default()),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        tool_results(&model.requests()[1]),
        vec![(
            "t1".to_owned(),
            format!(
                "only Read, Grep, Glob, read-only Bash, and Edit/Write within {ROOT} are allowed"
            ),
            true
        )]
    );
}

pub(crate) fn state(content: &str) -> FileState {
    FileState {
        content: content.to_owned(),
        baseline: rust_cli_tools::file_state::Baseline::Version(
            rust_cli_kernel_api::env::FileVersion::new(content),
        ),
        offset: None,
        limit: None,
        partial: false,
        not_in_context: false,
    }
}

#[test]
fn the_agents_read_state_is_a_copy_apart_from_mains_in_both_directions() {
    let (agents, files) = agents(
        Arc::new(ScriptedModel::new(Vec::new())),
        Vec::new(),
        None,
        None,
    );
    let session = SessionId::new("sess_1");
    let machine = MachineName::primary();
    files.set_at(&session, &machine, "/m/index.md", state("main saw this"));
    let copy = agents.copy_read_state(&session);
    let key = copy.key().clone();
    assert_ne!(key, session, "a table of its own");
    // The copy starts as Main's table was at scheduling.
    assert_eq!(
        files.get_at(&key, &machine, "/m/index.md").unwrap().content,
        "main saw this"
    );
    // What the agent reads and writes stays in the copy.
    files.set_at(&key, &machine, "/m/index.md", state("the agent wrote this"));
    files.set_at(
        &key,
        &machine,
        "/m/new.md",
        state("a new file of the agent"),
    );
    assert_eq!(
        files
            .get_at(&session, &machine, "/m/index.md")
            .unwrap()
            .content,
        "main saw this"
    );
    assert!(files.get_at(&session, &machine, "/m/new.md").is_none());
    // What Main reads while the run goes does not reach the copy, and Main keeps its own record.
    files.set_at(
        &session,
        &machine,
        "/m/later.md",
        state("main read this later"),
    );
    assert!(files.get_at(&key, &machine, "/m/later.md").is_none());
    assert!(files.get_at(&session, &machine, "/m/later.md").is_some());
    // A snapshot that is dropped frees its table.
    drop(copy);
    assert!(files.get_at(&key, &machine, "/m/index.md").is_none());
    assert!(files.get_at(&session, &machine, "/m/index.md").is_some());
}

#[test]
fn every_copy_has_its_own_key() {
    let (agents, _files) = agents(
        Arc::new(ScriptedModel::new(Vec::new())),
        Vec::new(),
        None,
        None,
    );
    let session = SessionId::new("sess_1");
    let first = agents.copy_read_state(&session);
    let second = agents.copy_read_state(&session);
    assert_ne!(first.key(), second.key());
}

#[tokio::test]
async fn an_incognito_session_without_system_prompt_overrides_ignores_the_extraction_override() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("memory");
    std::fs::create_dir_all(&root).unwrap();
    let home = dir.path().join("home");
    let prompts = home.join(".zcode/system-prompt");
    std::fs::create_dir_all(&prompts).unwrap();
    std::fs::write(prompts.join("memory-extraction.md"), "Override text.\n").unwrap();
    let model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "Nothing to save.",
    ])]));
    let (agents, _files) = agents(
        model.clone(),
        tools(&Arc::default(), &["Read"]),
        None,
        Some(home),
    );
    agents.incognito.record(
        &SessionId::new("sess_1"),
        Some(rust_cli_kernel_api::incognito::IncognitoProfile::LOCKDOWN),
    );
    agents
        .extract(
            job(root.to_str().unwrap()),
            Arc::new(Rows::default()),
            CancellationToken::new(),
        )
        .await;
    let prompt = last_text(&model.requests()[0]);
    assert!(!prompt.contains("Override text."), "{prompt}");
    assert!(
        prompt.contains("Analyze the most recent ~2 messages"),
        "{prompt}"
    );
}
