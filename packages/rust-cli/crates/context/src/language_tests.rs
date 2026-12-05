//! The reply language reminder on the main thread (specs/fork-rust-reply-language.md, acceptance cases 5, 6 and 8).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::compaction::PostCompactContext;
use rust_cli_kernel_api::env::{EnvFacts, EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, MessageId, SessionId};
use rust_cli_kernel_api::incognito::{IncognitoProfile, IncognitoProfiles};
use rust_cli_kernel_api::message::{
    AttachmentMessage, AttachmentRole, CompactBoundary, CompactTrigger, ContentBlock, Message,
    PreservedSegment, SystemMessage, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::model::{ModelSelection, QuerySource};
use rust_cli_kernel_api::orchestration::{ContextBuilder, ContextRequest};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::reply_language::{self, ReplyLanguageSource};
use rust_cli_kernel_api::testing::{FixedClock, MemoryEnvironment, SequentialIds};
use serde_json::Value;

use crate::{ContextConfig, ContextPorts, NoListings, PromptAssembler, Surface};

/// A reader that answers from a script and counts the asks.
pub(crate) struct Scripted {
    answers: Mutex<VecDeque<Result<Option<String>, String>>>,
    pub(crate) asked: AtomicUsize,
    pub(crate) sessions: Mutex<Vec<SessionId>>,
}

impl Scripted {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::default(),
            asked: AtomicUsize::new(0),
            sessions: Mutex::default(),
        })
    }

    pub(crate) fn answer(&self, answer: Result<Option<String>, String>) {
        self.answers.lock().unwrap().push_back(answer);
    }

    pub(crate) fn asks(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl ReplyLanguageSource for Scripted {
    async fn read(&self, session: &SessionId) -> Result<Option<String>, String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.sessions.lock().unwrap().push(session.clone());
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err("no answer scripted".to_owned()))
    }
}

pub(crate) fn assembler(
    source: Option<Arc<Scripted>>,
    incognito: Option<IncognitoProfile>,
) -> PromptAssembler {
    let env = Arc::new(MemoryEnvironment::new(EnvFacts {
        cwd: EnvPath::new("/work/repo"),
        platform: "linux".to_owned(),
        os_version: "Linux 6.8.0".to_owned(),
        shell: "bash".to_owned(),
        is_git_repo: false,
        home: Some(EnvPath::new("/home/u")),
        uid: None,
    }));
    let profiles = IncognitoProfiles::default();
    profiles.record(&SessionId::new("s"), incognito);
    let context = PromptAssembler::new(
        ContextPorts {
            info: env.clone(),
            files: env.clone(),
            shell: env.clone(),
            git: env,
            clock: Arc::new(FixedClock(1_792_224_000_000)),
            ids: Arc::new(SequentialIds::default()),
            listings: Arc::new(NoListings),
        },
        ContextConfig::new(Surface::Print),
    )
    .with_incognito(profiles);
    match source {
        Some(source) => context.with_reply_language(source),
        None => context,
    }
}

pub(crate) fn request(source: QuerySource) -> ContextRequest {
    ContextRequest {
        tool_names: vec!["Read".to_owned()],
        ..ContextRequest::new(
            SessionId::new("s"),
            WorkspaceRef {
                environment: EnvironmentId::new("local"),
                root: EnvPath::new("/work/repo"),
            },
            source,
            PermissionMode::Default,
            ModelSelection::new("p".to_owned(), rust_cli_base::models::GLM_5_3.to_owned()),
        )
    }
}

pub(crate) fn human() -> Message {
    Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("prompt"),
        content: vec![ContentBlock::Text {
            text: "hi".to_owned(),
        }],
        origin: UserOrigin::Human,
    })
}

pub(crate) fn boundary() -> Message {
    boundary_keeping(None)
}

/// A compaction boundary that keeps the messages `head` to `tail`: they stay where they are in the log, before the boundary.
pub(crate) fn boundary_keeping(preserved: Option<(&str, &str)>) -> Message {
    Message::System(SystemMessage::CompactBoundary(CompactBoundary {
        id: MessageId::new("boundary"),
        trigger: CompactTrigger::Manual,
        pre_tokens: 0,
        summary: MessageId::new("summary"),
        preserved: preserved.map(|(head, tail)| PreservedSegment {
            head: MessageId::new(head),
            anchor: MessageId::new("summary"),
            tail: MessageId::new(tail),
        }),
        discovered_tools: Vec::new(),
    }))
}

/// A `language` attachment as the store hands it back: the wrapped text, no data (what Node wrote).
pub(crate) fn language_attachment(body: &str) -> Message {
    language_attachment_with("language", body)
}

pub(crate) fn language_attachment_with(id: &str, body: &str) -> Message {
    Message::Attachment(AttachmentMessage {
        id: MessageId::new(id),
        source: reply_language::SOURCE.to_owned(),
        text: rust_cli_base::reminder::wrap(body),
        data: Value::Null,
    })
}

/// What the model sees of the log: the active history (the last boundary, and the segment it kept).
pub(crate) fn visible(log: &[Message]) -> Vec<Message> {
    rust_cli_kernel_api::history::active(log)
        .into_iter()
        .map(std::borrow::Cow::into_owned)
        .collect()
}

/// The unwrapped texts of the `language` attachments in `messages`, in order.
pub(crate) fn language_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::Attachment(attachment) if attachment.source == reply_language::SOURCE => {
                Some(rust_cli_base::reminder::unwrap(&attachment.text).to_owned())
            }
            _ => None,
        })
        .collect()
}

/// The sources of a collection, without the token budget reminder that closes every main thread collection.
fn sources(attachments: &[AttachmentMessage]) -> Vec<&str> {
    attachments
        .iter()
        .map(|a| a.source.as_str())
        .filter(|source| *source != "total_tokens_reminder")
        .collect()
}

#[tokio::test]
async fn a_main_thread_collection_reads_once_and_announces_the_language() {
    let source = Scripted::new();
    source.answer(Ok(Some("日本語".to_owned())));
    let context = assembler(Some(source.clone()), None);
    let found = context
        .turn_attachments(request(QuerySource::MainThread), &[human()])
        .await
        .unwrap();
    assert_eq!(source.asks(), 1);
    assert_eq!(*source.sessions.lock().unwrap(), [SessionId::new("s")]);
    let language: Vec<&AttachmentMessage> = found
        .iter()
        .filter(|a| a.source == reply_language::SOURCE)
        .collect();
    assert_eq!(language.len(), 1);
    let one = language[0];
    // The text Node persists: the wrapped body, no data, a system-role reminder like the model identity.
    assert_eq!(
        one.text,
        rust_cli_base::reminder::wrap(&reply_language::body("日本語"))
    );
    assert_eq!(one.data, Value::Null);
    assert_eq!(one.role(), AttachmentRole::System);
}

#[tokio::test]
async fn the_language_follows_the_model_identity_in_the_request() {
    let source = Scripted::new();
    source.answer(Ok(Some("English".to_owned())));
    let context = assembler(Some(source), None);
    let found = context
        .turn_attachments(request(QuerySource::MainThread), &[human()])
        .await
        .unwrap();
    assert_eq!(sources(&found), ["environment", "model", "language"]);
}

#[tokio::test]
async fn only_the_main_thread_reads() {
    let source = Scripted::new();
    source.answer(Ok(Some("English".to_owned())));
    let context = assembler(Some(source.clone()), None);
    for other in [
        QuerySource::Subagent("general-purpose".to_owned()),
        QuerySource::Subagent("workflow_actor".to_owned()),
        QuerySource::Compact,
    ] {
        let found = context
            .turn_attachments(request(other.clone()), &[human()])
            .await
            .unwrap();
        assert!(
            language_texts(
                &found
                    .iter()
                    .cloned()
                    .map(Message::Attachment)
                    .collect::<Vec<_>>()
            )
            .is_empty(),
            "{other:?}"
        );
    }
    let started = context
        .start_attachments(
            request(QuerySource::Subagent("general-purpose".to_owned())),
            &[human()],
        )
        .await
        .unwrap();
    assert!(started.iter().all(|a| a.source != reply_language::SOURCE));
    assert_eq!(source.asks(), 0, "a child never asks the Host");
}

#[tokio::test]
async fn without_a_reader_nothing_is_read_or_announced() {
    let context = assembler(None, None);
    let found = context
        .turn_attachments(request(QuerySource::MainThread), &[human()])
        .await
        .unwrap();
    assert!(found.iter().all(|a| a.source != reply_language::SOURCE));
}

#[tokio::test]
async fn a_failed_read_announces_nothing_and_the_next_collection_asks_again() {
    let source = Scripted::new();
    source.answer(Err("did not reply in time".to_owned()));
    source.answer(Ok(Some("Русский".to_owned())));
    let context = assembler(Some(source.clone()), None);
    let first = context
        .turn_attachments(request(QuerySource::MainThread), &[human()])
        .await
        .unwrap();
    assert!(first.iter().all(|a| a.source != reply_language::SOURCE));
    let second = context
        .turn_attachments(request(QuerySource::MainThread), &[human()])
        .await
        .unwrap();
    assert_eq!(source.asks(), 2);
    assert_eq!(
        second
            .iter()
            .filter(|a| a.source == reply_language::SOURCE)
            .count(),
        1
    );
}

#[tokio::test]
async fn a_reminder_written_by_node_dedupes_the_same_language_and_not_another() {
    let source = Scripted::new();
    source.answer(Ok(Some("English".to_owned())));
    source.answer(Ok(Some("Deutsch".to_owned())));
    let context = assembler(Some(source), None);
    let history = vec![
        human(),
        language_attachment(&reply_language::body("English")),
    ];
    let same = context
        .turn_attachments(request(QuerySource::MainThread), &history)
        .await
        .unwrap();
    assert!(same.iter().all(|a| a.source != reply_language::SOURCE));
    let changed = context
        .turn_attachments(request(QuerySource::MainThread), &history)
        .await
        .unwrap();
    let texts: Vec<String> = changed
        .iter()
        .filter(|a| a.source == reply_language::SOURCE)
        .map(|a| rust_cli_base::reminder::unwrap(&a.text).to_owned())
        .collect();
    assert_eq!(texts, [reply_language::body("Deutsch")]);
}

#[tokio::test]
async fn an_incognito_session_without_the_environment_still_announces_and_restates() {
    let source = Scripted::new();
    source.answer(Ok(Some("日本語".to_owned())));
    let context = assembler(Some(source), Some(IncognitoProfile::LOCKDOWN));
    let found = context
        .turn_attachments(request(QuerySource::MainThread), &[human()])
        .await
        .unwrap();
    assert_eq!(sources(&found), ["language"]);
    // The compaction restate is not behind the environment gate either.
    let pre = vec![
        human(),
        language_attachment(&reply_language::body("日本語")),
    ];
    let restated = context
        .post_compact_with_history(request(QuerySource::MainThread), &pre, &[])
        .await
        .unwrap();
    assert_eq!(sources(&restated), ["language"]);
}

/// Spec L11: a desktop session resumed in the TUI or `-p` (no reader) keeps its old `language` attachment but a compaction
/// there must not persist a new reminder.
#[tokio::test]
async fn without_a_reader_a_compaction_restates_nothing() {
    let context = assembler(None, None);
    let pre = vec![
        human(),
        language_attachment(&reply_language::body("日本語")),
    ];
    let restated = context
        .post_compact_with_history(request(QuerySource::MainThread), &pre, &[])
        .await
        .unwrap();
    assert!(restated.iter().all(|a| a.source != reply_language::SOURCE));
}

#[tokio::test]
async fn a_collection_that_is_not_due_does_not_read() {
    let source = Scripted::new();
    let context = assembler(Some(source.clone()), None);
    // The last message is the goal prompt of `/goal`: Node's input attachment group is not collected after it.
    let goal = Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("goal"),
        content: vec![ContentBlock::Text {
            text: "goal".to_owned(),
        }],
        origin: UserOrigin::Meta {
            source: rust_cli_kernel_api::goal::PROMPT_SOURCE.to_owned(),
        },
    });
    let found = context
        .turn_attachments(request(QuerySource::MainThread), &[human(), goal])
        .await
        .unwrap();
    assert!(found.is_empty());
    assert_eq!(source.asks(), 0);
}

/// The segment a compaction keeps stays before the boundary in the log, and the model sees it: a language announced in it
/// is the last announcement, so the same value is not announced again (E2E RL05 counts exactly one reminder).
#[tokio::test]
async fn a_language_in_the_kept_segment_dedupes_the_next_collection() {
    let source = Scripted::new();
    source.answer(Ok(Some("Deutsch".to_owned())));
    source.answer(Ok(Some("English".to_owned())));
    let context = assembler(Some(source), None);
    let log = vec![
        human(),
        language_attachment_with("kept", &reply_language::body("Deutsch")),
        boundary_keeping(Some(("kept", "kept"))),
    ];
    let same = context
        .turn_attachments(request(QuerySource::MainThread), &log)
        .await
        .unwrap();
    assert!(
        same.iter().all(|a| a.source != reply_language::SOURCE),
        "the kept announcement is the last one"
    );
    let changed = context
        .turn_attachments(request(QuerySource::MainThread), &log)
        .await
        .unwrap();
    assert_eq!(
        changed
            .iter()
            .filter(|a| a.source == reply_language::SOURCE)
            .count(),
        1
    );
    // The kept announcement is also why the compaction restates nothing.
    let restated = context
        .post_compact_with_history(
            request(QuerySource::MainThread),
            &log[..2],
            &[language_attachment_with(
                "kept",
                &reply_language::body("Deutsch"),
            )],
        )
        .await
        .unwrap();
    assert!(restated.iter().all(|a| a.source != reply_language::SOURCE));
}

#[tokio::test]
async fn the_history_after_the_boundary_is_what_dedupes() {
    // A language announced before the boundary and not restated is not in the history Node sees: it is announced again.
    let source = Scripted::new();
    source.answer(Ok(Some("English".to_owned())));
    let context = assembler(Some(source), None);
    let history = vec![
        language_attachment(&reply_language::body("English")),
        boundary(),
        human(),
    ];
    let found = context
        .turn_attachments(request(QuerySource::MainThread), &history)
        .await
        .unwrap();
    assert_eq!(
        found
            .iter()
            .filter(|a| a.source == reply_language::SOURCE)
            .count(),
        1
    );
}
