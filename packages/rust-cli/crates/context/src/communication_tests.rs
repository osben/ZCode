//! The Communication section of the desktop app-server (specs/fork-rust-communication-prompt.md), against the output of
//! Node's own code (`tests/golden/communication-prompt.json` and `prompts/system/communication.txt`, both written by
//! `scripts/rust-cli/communication-prompt-goldens.ts`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::env::{EnvFacts, EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, MessageId, SessionId};
use rust_cli_kernel_api::incognito::{IncognitoProfile, IncognitoProfiles};
use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::model::{ModelSelection, QuerySource};
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::prompt_overrides::{PromptOverrides, SystemPromptOverrides};
use rust_cli_kernel_api::testing::{FixedClock, MemoryEnvironment, SequentialIds};
use serde_json::Value;

use crate::{
    CommunicationPrompt, ContextConfig, ContextPorts, NoListings, PromptAssembler, Surface,
};

/// What Node renders by default, and the override cases.
fn golden() -> Value {
    serde_json::from_str(include_str!("../tests/golden/communication-prompt.json")).unwrap()
}

fn node_default() -> String {
    golden()["default"].as_str().unwrap().to_owned()
}

fn facts() -> EnvFacts {
    EnvFacts {
        cwd: EnvPath::new("/work/repo"),
        platform: "linux".to_owned(),
        os_version: "Linux 6.8.0".to_owned(),
        shell: "bash".to_owned(),
        is_git_repo: false,
        home: Some(EnvPath::new("/home/u")),
        uid: None,
    }
}

/// A fixed override answer, counting the asks.
pub(crate) struct Overrides {
    answer: Mutex<SystemPromptOverrides>,
    pub(crate) asked: AtomicUsize,
}

impl Overrides {
    fn new(text: Option<&str>) -> Arc<Self> {
        Self::with(SystemPromptOverrides {
            communication: text.map(str::to_owned),
            ..SystemPromptOverrides::default()
        })
    }

    pub(crate) fn with(answer: SystemPromptOverrides) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(answer),
            asked: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl PromptOverrides for Overrides {
    async fn overrides(&self, _session: &SessionId) -> SystemPromptOverrides {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.answer.lock().unwrap().clone()
    }
}

fn assembler(
    prompt: CommunicationPrompt,
    overrides: Option<Arc<Overrides>>,
    incognito: Option<IncognitoProfile>,
) -> PromptAssembler {
    let mut config = ContextConfig::new(Surface::Print);
    config.communication = prompt;
    assembler_with(config, overrides, incognito)
}

pub(crate) fn assembler_with(
    config: ContextConfig,
    overrides: Option<Arc<Overrides>>,
    incognito: Option<IncognitoProfile>,
) -> PromptAssembler {
    let env = Arc::new(MemoryEnvironment::new(facts()));
    let profiles = IncognitoProfiles::default();
    profiles.record(&SessionId::new("s"), incognito);
    let mut context = PromptAssembler::new(
        ContextPorts {
            info: env.clone(),
            files: env.clone(),
            shell: env.clone(),
            git: env,
            clock: Arc::new(FixedClock(1_792_224_000_000)),
            ids: Arc::new(SequentialIds::default()),
            listings: Arc::new(NoListings),
        },
        config,
    )
    .with_incognito(profiles);
    if let Some(overrides) = overrides {
        context = context.with_prompt_overrides(overrides);
    }
    context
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

/// The session block of the system text (the last block), as the model reads it.
async fn session_block(context: &PromptAssembler, source: QuerySource) -> String {
    let built = context
        .step(request(source), &[human()])
        .await
        .expect("a request is built");
    built.system.last().unwrap().text.clone()
}

async fn main_block(context: &PromptAssembler) -> String {
    session_block(context, QuerySource::MainThread).await
}

const PRONOUNS: &str = "When you use a pronoun for someone";
const CONFIRM: &str = "For actions that are hard to reverse or outward-facing";

#[test]
fn the_text_file_is_nodes_default_constant() {
    assert_eq!(rust_cli_prompts::texts::communication(), node_default());
    let golden = golden();
    assert_eq!(golden["sectionName"], "Dynamic Behavior");
    assert!(golden["default"].as_str().unwrap().len() > 3000);
    // The pronoun paragraph and the confirm-first paragraph are inside Node's text, which is why a desktop session sends
    // neither of them again. Rust's own Caution wording is an older variant of the second one, so it is not used there.
    assert!(node_default().contains(rust_cli_prompts::texts::pronouns()));
    assert!(node_default().ends_with(rust_cli_prompts::texts::communication_confirmation()));
    assert_eq!(
        golden["confirmation"].as_str().unwrap(),
        rust_cli_prompts::texts::communication_confirmation()
    );
}

/// The Node option puts Node's text first in the session block, joined by one blank line to what follows, and sends the
/// pronoun and confirm-first paragraphs once, inside it.
#[tokio::test]
async fn the_desktop_sends_nodes_text_once_as_the_first_session_section() {
    let context = assembler(CommunicationPrompt::Node, None, None);
    let session = main_block(&context).await;
    let expected = format!("{}\n\n# Context management", node_default());
    assert!(
        session.starts_with(&expected),
        "the session block does not start with Node's text:\n{session}"
    );
    assert_eq!(session.matches(PRONOUNS).count(), 1, "{session}");
    assert_eq!(session.matches(CONFIRM).count(), 1, "{session}");
}

#[tokio::test]
async fn the_desktop_lists_one_communication_row() {
    let context = assembler(CommunicationPrompt::Node, None, None);
    let analysis = context
        .analysis(&request(QuerySource::MainThread), &[human()])
        .await
        .unwrap();
    let names: Vec<&str> = analysis
        .sections
        .iter()
        .map(|section| section.name)
        .collect();
    assert_eq!(
        names,
        [
            "Core instructions",
            "Communication",
            "Context management",
            "Working style",
            "Token budget"
        ]
    );
    let communication = analysis
        .sections
        .iter()
        .find(|section| section.name == "Communication")
        .unwrap();
    assert_eq!(communication.text, node_default());
}

#[tokio::test]
async fn the_lean_profile_keeps_the_three_short_sections_and_reads_no_override() {
    let overrides = Overrides::new(Some("Speak plainly."));
    let context = assembler(CommunicationPrompt::Lean, Some(overrides.clone()), None);
    let session = main_block(&context).await;
    let lean = format!(
        "{}\n\n{}\n\n{}",
        rust_cli_prompts::texts::communication_lean(),
        rust_cli_prompts::texts::pronouns(),
        rust_cli_prompts::texts::action_caution()
    );
    assert!(session.starts_with(&lean), "{session}");
    assert!(!session.contains("# Communicating with the user"));
    assert!(!session.contains("Speak plainly."));
    assert_eq!(overrides.asked.load(Ordering::SeqCst), 0);
}

/// Each golden case is what Node's builder rendered for that file text; a blank or empty file is not an override.
#[tokio::test]
async fn an_override_replaces_the_whole_section_as_nodes_builder_does() {
    let golden = golden();
    let cases = golden["overrides"].as_array().unwrap();
    assert!(cases.len() >= 5);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let text = case["override"].as_str().unwrap();
        // The port hands over the trimmed text of a usable file; the builder trims again, so both give Node's result.
        let handed = rust_cli_base::js::string::trim(text);
        let overrides = Overrides::new((!handed.is_empty()).then_some(handed));
        let context = assembler(CommunicationPrompt::Node, Some(overrides), None);
        let session = main_block(&context).await;
        let expected = format!(
            "{}\n\n# Context management",
            case["content"].as_str().unwrap()
        );
        assert!(session.starts_with(&expected), "{name}: {session}");
        if !handed.is_empty() {
            assert!(!session.contains("# Communicating with the user"), "{name}");
            assert!(!session.contains(PRONOUNS), "{name}");
            assert!(!session.contains(CONFIRM), "{name}");
        }
    }
}

#[tokio::test]
async fn the_override_is_asked_once_per_session_request_and_only_for_main_requests() {
    let overrides = Overrides::new(Some("Speak plainly."));
    let context = assembler(CommunicationPrompt::Node, Some(overrides.clone()), None);
    let main = main_block(&context).await;
    assert!(main.starts_with("Speak plainly.\n\n"));
    // A compaction request of the main loop is a main request.
    let compact = session_block(&context, QuerySource::Compact).await;
    assert!(compact.starts_with("Speak plainly.\n\n"), "{compact}");
    let asked_for_main = overrides.asked.load(Ordering::SeqCst);
    assert!(asked_for_main >= 1);
    // A side request gets Node's default text and never asks.
    let side = session_block(
        &context,
        QuerySource::Side(rust_cli_kernel_api::side_request::SideSource::SessionTitle),
    )
    .await;
    assert!(side.starts_with(&node_default()), "{side}");
    assert!(!side.contains("Speak plainly."));
    assert_eq!(overrides.asked.load(Ordering::SeqCst), asked_for_main);
}

/// An incognito session without `systemPromptOverrides` ignores the override file and does not ask the port.
#[tokio::test]
async fn incognito_without_overrides_gets_the_default_text() {
    let overrides = Overrides::new(Some("Speak plainly."));
    let profile = IncognitoProfile {
        harness: true,
        system_prompt_overrides: false,
        ..IncognitoProfile::LOCKDOWN
    };
    let context = assembler(
        CommunicationPrompt::Node,
        Some(overrides.clone()),
        Some(profile),
    );
    let session = main_block(&context).await;
    assert!(session.starts_with(&node_default()), "{session}");
    assert_eq!(overrides.asked.load(Ordering::SeqCst), 0);

    // With the toggle kept, the override applies.
    let keeps = IncognitoProfile {
        system_prompt_overrides: true,
        ..profile
    };
    let context = assembler(
        CommunicationPrompt::Node,
        Some(Overrides::new(Some("Speak plainly."))),
        Some(keeps),
    );
    assert!(main_block(&context).await.starts_with("Speak plainly."));
}

/// Without `harness` the section is gone; the confirm-first paragraph stays once, as the floor, in the static block.
#[tokio::test]
async fn incognito_without_harness_keeps_only_the_confirm_first_paragraph() {
    let context = assembler(
        CommunicationPrompt::Node,
        Some(Overrides::new(Some("Speak plainly."))),
        Some(IncognitoProfile::LOCKDOWN),
    );
    let session = main_block(&context).await;
    assert!(!session.contains("# Communicating with the user"));
    assert!(!session.contains("Speak plainly."));
    assert!(!session.contains(PRONOUNS));
    // The floor is the last paragraph of the identity (static) block, as Node's identity section has it, and no longer a
    // session section (specs/fork-rust-system-prompt-keys.md K5).
    assert!(!session.contains(CONFIRM), "{session}");
    let built = context
        .step(request(QuerySource::MainThread), &[human()])
        .await
        .unwrap();
    let stable = &built.system[0].text;
    assert_eq!(stable.matches(CONFIRM).count(), 1, "{stable}");
    assert!(stable.ends_with(golden()["confirmation"].as_str().unwrap()));
}

#[tokio::test]
async fn a_closed_session_drops_what_the_port_froze() {
    #[derive(Default)]
    struct Forgets(Mutex<Vec<String>>);
    #[async_trait]
    impl PromptOverrides for Forgets {
        async fn overrides(&self, _session: &SessionId) -> SystemPromptOverrides {
            SystemPromptOverrides::default()
        }
        fn forget(&self, session: &SessionId) {
            self.0.lock().unwrap().push(session.as_str().to_owned());
        }
    }
    let port = Arc::new(Forgets::default());
    let env = Arc::new(MemoryEnvironment::new(facts()));
    let context = PromptAssembler::new(
        ContextPorts {
            info: env.clone(),
            files: env.clone(),
            shell: env.clone(),
            git: env,
            clock: Arc::new(FixedClock(0)),
            ids: Arc::new(SequentialIds::default()),
            listings: Arc::new(NoListings),
        },
        ContextConfig::new(Surface::Print),
    )
    .with_prompt_overrides(port.clone());
    context.session_closed(&SessionId::new("gone"));
    assert_eq!(*port.0.lock().unwrap(), ["gone".to_owned()]);
}
