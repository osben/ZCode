//! The project memory profile of the desktop app-server (specs/fork-rust-project-memory.md, slice 2): the `# Memory` and
//! `# Memory, notes and feedback` sections, the MEMORY.md announcement and its read state seed, against the rendered output
//! of Node's own code (`crates/memory/tests/golden/*`, written by `scripts/rust-cli/project-memory-prompt-goldens.ts`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::compaction::PostCompactContext;
use rust_cli_kernel_api::env::{
    EnvError, EnvFacts, EnvPath, FileContent, FileVersion, ReadFile, WorkspaceRef,
};
use rust_cli_kernel_api::ids::{EnvironmentId, MessageId, SessionId};
use rust_cli_kernel_api::incognito::{IncognitoProfile, IncognitoProfiles};
use rust_cli_kernel_api::machine::Files;
use rust_cli_kernel_api::message::{
    AttachmentMessage, CompactBoundary, CompactTrigger, ContentBlock, Message, SystemMessage,
    UserMessage, UserOrigin,
};
use rust_cli_kernel_api::model::{ModelSelection, QuerySource};
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::project_memory::{MemoryRoots, ProjectMemory, ReadSeed};
use rust_cli_kernel_api::testing::{FixedClock, MemoryEnvironment, SequentialIds};
use serde_json::Value;

use crate::{ContextConfig, ContextPorts, NoListings, PromptAssembler, Surface};

const ROOT: &str = "/data/cli/memories/projects/repo-0123456789abcdef/memory";
const INDEX: &str = "- [Database test policy](database-test-policy.md) \u{2014} integration tests use isolated databases";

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

/// A fixed answer of the port, counting how often the assembler asks.
struct Roots {
    answer: Mutex<Option<ProjectMemory>>,
    asked: AtomicUsize,
}

impl Roots {
    fn new(index_as_context: bool, guidance: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(Some(ProjectMemory {
                root: PathBuf::from(ROOT),
                index_as_context,
                guidance: guidance.map(str::to_owned),
            })),
            asked: AtomicUsize::new(0),
        })
    }

    fn closed() -> Arc<Self> {
        let roots = Self::new(false, None);
        *roots.answer.lock().unwrap() = None;
        roots
    }
}

#[async_trait]
impl MemoryRoots for Roots {
    async fn project(&self, _request: &ContextRequest) -> Option<ProjectMemory> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.answer.lock().unwrap().clone()
    }
}

type Seeded = (String, String, String, FileVersion, bool);

#[derive(Default)]
struct Seeds(Mutex<Vec<Seeded>>);

impl ReadSeed for Seeds {
    fn seed(
        &self,
        session: &SessionId,
        path: &str,
        content: &str,
        version: FileVersion,
        partial: bool,
    ) {
        self.0.lock().unwrap().push((
            session.as_str().to_owned(),
            path.to_owned(),
            content.to_owned(),
            version,
            partial,
        ));
    }
}

/// Files that fail the MEMORY.md read with an IO error instead of not-found, and delegate everything else.
struct Flaky {
    inner: Arc<MemoryEnvironment>,
    broken: Mutex<bool>,
    /// Paths (by suffix) whose read fails with an IO error, as an unreadable instruction file does.
    broken_files: Mutex<Vec<String>>,
    /// Served instead of the file for MEMORY.md (the file changed on disk).
    replacement: Mutex<Option<String>>,
}

#[async_trait]
impl Files for Flaky {
    async fn read_file(
        &self,
        workspace: &WorkspaceRef,
        request: ReadFile,
    ) -> Result<FileContent, EnvError> {
        if *self.broken.lock().unwrap() && request.path.as_str().ends_with("/MEMORY.md") {
            return Err(EnvError::Io {
                message: "device busy".to_owned(),
            });
        }
        if self
            .broken_files
            .lock()
            .unwrap()
            .iter()
            .any(|suffix| request.path.as_str().ends_with(suffix.as_str()))
        {
            return Err(EnvError::Io {
                message: "permission denied".to_owned(),
            });
        }
        if request.path.as_str().ends_with("/MEMORY.md")
            && let Some(text) = self.replacement.lock().unwrap().clone()
        {
            return Ok(FileContent {
                bytes: text.into_bytes(),
                version: FileVersion::new("v2"),
            });
        }
        self.inner.read_file(workspace, request).await
    }

    async fn write_file(
        &self,
        workspace: &WorkspaceRef,
        context: rust_cli_kernel_api::env::OperationContext,
        request: rust_cli_kernel_api::env::WriteFile,
    ) -> Result<rust_cli_kernel_api::env::WriteReceipt, EnvError> {
        self.inner.write_file(workspace, context, request).await
    }

    async fn stat(
        &self,
        workspace: &WorkspaceRef,
        request: rust_cli_kernel_api::env_files::StatFile,
    ) -> Result<Option<rust_cli_kernel_api::env_files::FileStat>, EnvError> {
        self.inner.stat(workspace, request).await
    }

    async fn list_dir(
        &self,
        workspace: &WorkspaceRef,
        request: rust_cli_kernel_api::env_files::ListDir,
    ) -> Result<Vec<rust_cli_kernel_api::env_files::DirEntry>, EnvError> {
        self.inner.list_dir(workspace, request).await
    }
}

struct Setup {
    context: PromptAssembler,
    roots: Arc<Roots>,
    seeds: Arc<Seeds>,
    flaky: Arc<Flaky>,
}

fn setup(env: MemoryEnvironment, roots: Arc<Roots>) -> Setup {
    setup_budget(env, roots, true)
}

fn setup_budget(env: MemoryEnvironment, roots: Arc<Roots>, token_budget: bool) -> Setup {
    let env = Arc::new(env);
    let flaky = Arc::new(Flaky {
        inner: env.clone(),
        broken: Mutex::new(false),
        replacement: Mutex::new(None),
        broken_files: Mutex::new(Vec::new()),
    });
    let seeds = Arc::new(Seeds::default());
    let context = PromptAssembler::new(
        ContextPorts {
            info: env.clone(),
            files: flaky.clone(),
            shell: env.clone(),
            git: env,
            clock: Arc::new(FixedClock(1_792_224_000_000)),
            ids: Arc::new(SequentialIds::default()),
            listings: Arc::new(NoListings),
        },
        {
            let mut config = ContextConfig::new(Surface::Print);
            config.token_budget = token_budget;
            config
        },
    )
    .with_memory_roots(roots.clone())
    .with_read_seed(seeds.clone());
    Setup {
        context,
        roots,
        seeds,
        flaky,
    }
}

fn environment() -> MemoryEnvironment {
    MemoryEnvironment::new(facts()).with_file(&format!("{ROOT}/MEMORY.md"), &format!("{INDEX}\n"))
}

fn request() -> ContextRequest {
    ContextRequest {
        tool_names: vec!["Read".to_owned()],
        ..ContextRequest::new(
            SessionId::new("s"),
            WorkspaceRef {
                environment: EnvironmentId::new("local"),
                root: EnvPath::new("/work/repo"),
            },
            QuerySource::MainThread,
            PermissionMode::Default,
            ModelSelection::new("p".to_owned(), rust_cli_base::models::GLM_5_3.to_owned()),
        )
    }
}

fn human() -> Message {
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

fn boundary() -> Message {
    Message::System(SystemMessage::CompactBoundary(CompactBoundary {
        id: MessageId::new("boundary"),
        trigger: CompactTrigger::Auto,
        pre_tokens: 1,
        summary: MessageId::new("summary"),
        discovered_tools: Vec::new(),
        preserved: None,
    }))
}

/// One step as the query loop takes it: the system text and the attachments it persists.
async fn step(context: &PromptAssembler, history: &[Message]) -> (String, Vec<AttachmentMessage>) {
    let built = context.step(request(), history).await.unwrap();
    let system = built
        .system
        .iter()
        .map(|block| block.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    (system, built.attachments)
}

fn instructions(attachments: &[AttachmentMessage]) -> Option<String> {
    attachments
        .iter()
        .find(|item| item.source == "instructions")
        .map(|item| rust_cli_base::reminder::unwrap(&item.text).to_owned())
}

fn golden(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn fixture(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    text.strip_suffix('\n').unwrap_or(&text).to_owned()
}

/// The desktop E2E's slice of the system text: from `# Memory\n\n` to `\n\n# Context management`.
fn memory_section(system: &str) -> &str {
    let start = system.find("# Memory\n\n").unwrap();
    let end = start + system[start..].find("\n\n# Context management").unwrap();
    &system[start..end]
}

/// The desktop E2E's slice of the announcement: the preamble, then the MEMORY.md source up to the reminder close.
fn index_block(text: &str) -> String {
    let start = text
        .find("Codebase and user instructions are shown below.")
        .unwrap();
    let first_source = start + text[start..].find("\n\nContents of ").unwrap();
    let source = first_source
        + text[first_source..]
            .find(&format!("Contents of {ROOT}/MEMORY.md"))
            .unwrap();
    let end = source
        + text[source..]
            .find("\n</system-reminder>")
            .unwrap_or(text.len() - source);
    format!("{}\n\n{}", &text[start..first_source], &text[source..end])
}

#[tokio::test]
async fn the_memory_section_equals_nodes_fixture() {
    let run = setup(environment(), Roots::new(false, None));
    let (system, _) = step(&run.context, &[human()]).await;
    let expected = fixture(include_str!(
        "../../memory/tests/golden/main-memory-default-index.md"
    ))
    .replace("<MEMORY_ROOT>", ROOT);
    assert_eq!(memory_section(&system), expected);
}

/// The E2E reads the announcement out of the request body, where the reminder tags are still around it.
#[tokio::test]
async fn the_index_announcement_equals_nodes_fixture() {
    let run = setup(environment(), Roots::new(false, None));
    let (_, attachments) = step(&run.context, &[human()]).await;
    let item = attachments
        .iter()
        .find(|item| item.source == "instructions")
        .unwrap();
    let expected = fixture(include_str!(
        "../../memory/tests/golden/main-memory-index.md"
    ))
    .replace("<MEMORY_INDEX_PATH>", &format!("{ROOT}/MEMORY.md"));
    assert_eq!(index_block(&item.text), expected);
    // Neither heading of the old banner is part of it.
    assert!(!item.text.contains("# agentsMd") && !item.text.contains("# claudeMd"));
    assert_eq!(item.text.matches("After writing the file").count(), 0);
}

#[tokio::test]
async fn every_section_case_equals_what_nodes_builder_rendered() {
    let cases = golden(include_str!(
        "../../memory/tests/golden/project-memory-sections.json"
    ));
    let cases = cases["sections"].as_array().unwrap();
    assert!(cases.len() >= 8);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let guidance = case["override"].as_str();
        let run = setup(
            environment(),
            Roots::new(
                false,
                guidance.map(str::trim).filter(|text| !text.is_empty()),
            ),
        );
        let (system, _) = step(&run.context, &[human()]).await;
        let expected = case["content"].as_str().unwrap();
        assert!(
            system.contains(&format!("\n\n{expected}\n\n# Context management"))
                || system.contains(&format!("\n\n{expected}\n\n# Environment")),
            "{name}: the section is not directly before Context management\n{system}"
        );
    }
}

#[tokio::test]
async fn the_guidance_text_file_is_nodes_default_template() {
    let cases = golden(include_str!(
        "../../memory/tests/golden/project-memory-sections.json"
    ));
    assert_eq!(
        rust_cli_prompts::texts::project_memory_guidance(),
        cases["guidanceTemplate"].as_str().unwrap()
    );
    assert_eq!(
        rust_cli_prompts::texts::project_memory_notes(),
        cases["notes"].as_str().unwrap()
    );
}

#[tokio::test]
async fn every_announcement_case_equals_what_nodes_builder_rendered() {
    let cases = golden(include_str!(
        "../../memory/tests/golden/project-memory-announcement.json"
    ));
    let cases = cases["cases"].as_array().unwrap();
    assert!(cases.len() >= 20);
    let mut checked = 0;
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let sources = case["sources"].as_array().unwrap();
        if sources.iter().any(|source| source["truncated"] == true) {
            continue;
        }
        let mut env = MemoryEnvironment::new(facts());
        for source in sources {
            let path = match source["scope"].as_str().unwrap() {
                "user" => "/home/u/.zcode/AGENTS.md",
                _ => "/work/repo/AGENTS.md",
            };
            env = env.with_file(path, source["content"].as_str().unwrap());
        }
        if let Some(index) = case["index"].as_str() {
            env = env.with_file(&format!("{ROOT}/MEMORY.md"), index);
        }
        let run = setup(env, Roots::new(case["indexAsContext"] == true, None));
        let (_, attachments) = step(&run.context, &[human()]).await;
        let text = instructions(&attachments);
        let expected = case["content"].as_str().map(str::to_owned);
        assert_eq!(text, expected, "{name}");
        checked += 1;
    }
    assert!(checked >= 18, "only {checked} cases were compared");
}

#[tokio::test]
async fn memory_sits_before_context_management_and_the_notes_follow_it() {
    let run = setup(environment(), Roots::new(false, None));
    let (system, _) = step(&run.context, &[human()]).await;
    let position = |needle: &str| system.find(needle).unwrap();
    assert!(position("# Memory\n") < position("# Context management"));
    assert!(position("# Context management") < position("# Memory, notes and feedback"));
    assert!(position("# Memory, notes and feedback") < position("tokens left</total_tokens>"));
    assert_eq!(system.matches("# Memory\n").count(), 1);
}

/// Node puts the execution worktree notice between Memory and Context management itself, so "directly before" holds
/// without a worktree and the notice is the only thing allowed in between.
#[tokio::test]
async fn the_worktree_notice_is_the_only_section_between_memory_and_context_management() {
    let run = setup(environment(), Roots::new(false, None));
    let mut request = request();
    request.execution_worktree = Some(rust_cli_kernel_api::orchestration::ExecutionWorktreeFact {
        path: EnvPath::new("/work/wt"),
        workspace: EnvPath::new("/work/repo"),
        branch: Some("a".to_owned()),
        missing: false,
    });
    let built = run.context.step(request, &[human()]).await.unwrap();
    let system = built
        .system
        .iter()
        .map(|block| block.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let memory = system.find("# Memory\n").unwrap();
    let context = system.find("# Context management").unwrap();
    let between = &system[memory..context];
    assert!(between.contains("# Environment\n"));
    assert!(between.contains("Execution worktree"));
}

#[tokio::test]
async fn a_closed_gate_sends_no_memory_text_and_no_notes_and_no_index() {
    let run = setup(environment(), Roots::closed());
    let (system, attachments) = step(&run.context, &[human()]).await;
    assert!(!system.contains("# Memory\n"));
    assert!(instructions(&attachments).is_none());
    assert!(run.seeds.0.lock().unwrap().is_empty());
    // A closed answer is not cached: the gate may open once the Host's answer is in.
    let before = run.roots.asked.load(Ordering::SeqCst);
    step(&run.context, &[human()]).await;
    assert!(run.roots.asked.load(Ordering::SeqCst) > before);
}

#[tokio::test]
async fn an_open_answer_is_asked_once_per_session_and_dropped_at_close() {
    let run = setup(environment(), Roots::new(false, None));
    step(&run.context, &[human()]).await;
    step(&run.context, &[human()]).await;
    assert_eq!(run.roots.asked.load(Ordering::SeqCst), 1);
    run.context.session_closed(&SessionId::new("s"));
    step(&run.context, &[human()]).await;
    assert_eq!(run.roots.asked.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_incognito_session_without_memory_asks_nothing_and_ignores_the_override() {
    let profiles = IncognitoProfiles::default();
    profiles.record(
        &SessionId::new("s"),
        Some(IncognitoProfile {
            memory: false,
            ..IncognitoProfile::LOCKDOWN
        }),
    );
    let run = setup(
        environment(),
        Roots::new(false, Some("custom {{memoryRoot}}")),
    );
    let context = run.context.with_incognito(profiles);
    let (system, attachments) = step(&context, &[human()]).await;
    assert!(!system.contains("# Memory\n"));
    assert!(instructions(&attachments).is_none());
    assert_eq!(run.roots.asked.load(Ordering::SeqCst), 0);

    // With memory kept but `systemPromptOverrides` off, the override file does not apply.
    let profiles = IncognitoProfiles::default();
    profiles.record(
        &SessionId::new("s"),
        Some(IncognitoProfile {
            memory: true,
            ..IncognitoProfile::LOCKDOWN
        }),
    );
    let run = setup(
        environment(),
        Roots::new(false, Some("custom {{memoryRoot}}")),
    );
    let context = run.context.with_incognito(profiles);
    let (system, _) = step(&context, &[human()]).await;
    assert!(system.contains("You have a persistent file-based memory"));
    assert!(!system.contains("custom "));
}

#[tokio::test]
async fn the_override_replaces_the_body_and_the_root_is_substituted() {
    let run = setup(
        environment(),
        Roots::new(false, Some("Save to {{memoryRoot}}/ only.")),
    );
    let (system, _) = step(&run.context, &[human()]).await;
    assert!(system.contains(&format!("Save to {ROOT}/ only.")));
    assert!(!system.contains("You have a persistent file-based memory"));
    // The notes section is not the override's to replace.
    assert!(system.contains("# Memory, notes and feedback"));
}

/// Node `readProjectMemoryIndex`: the index counts as read; `isPartialView` is whether the announced text differs from the
/// file.
#[tokio::test]
async fn the_index_is_seeded_into_the_read_state_with_the_partial_flag() {
    let cases = [
        (INDEX.to_owned(), false),
        (format!("{INDEX}\n"), true),
        (format!("<!-- c -->\n\n{INDEX}"), true),
        (format!("---\nk: v\n---\n{INDEX}"), true),
    ];
    for (raw, partial) in cases {
        let env = MemoryEnvironment::new(facts()).with_file(&format!("{ROOT}/MEMORY.md"), &raw);
        let run = setup(env, Roots::new(false, None));
        step(&run.context, &[human()]).await;
        let seeds = run.seeds.0.lock().unwrap();
        assert_eq!(seeds.len(), 1, "{raw:?}");
        let (session, path, content, _version, seeded_partial) = &seeds[0];
        assert_eq!(session, "s");
        assert_eq!(path, &format!("{ROOT}/MEMORY.md"));
        assert_eq!(content, &raw);
        assert_eq!(*seeded_partial, partial, "{raw:?}");
    }
}

#[tokio::test]
async fn an_empty_or_missing_index_announces_and_seeds_nothing() {
    for env in [
        MemoryEnvironment::new(facts()),
        MemoryEnvironment::new(facts()).with_file(&format!("{ROOT}/MEMORY.md"), "<!-- only -->\n"),
        MemoryEnvironment::new(facts()).with_file(&format!("{ROOT}/MEMORY.md"), "  \n"),
    ] {
        let run = setup(env, Roots::new(false, None));
        let (system, attachments) = step(&run.context, &[human()]).await;
        assert!(
            system.contains("# Memory\n"),
            "the section is sent even without an index"
        );
        assert!(instructions(&attachments).is_none());
        assert!(run.seeds.0.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn the_index_is_read_again_after_a_compaction_and_seeded_again() {
    let run = setup(environment(), Roots::new(false, None));
    let (_, first) = step(&run.context, &[human()]).await;
    assert!(instructions(&first).is_some());
    assert_eq!(run.seeds.0.lock().unwrap().len(), 1);
    let mut history = vec![human()];
    history.extend(first.into_iter().map(Message::Attachment));
    // Without a boundary the cached read is reused.
    step(&run.context, &history).await;
    assert_eq!(run.seeds.0.lock().unwrap().len(), 1);
    history.push(boundary());
    step(&run.context, &history).await;
    assert_eq!(run.seeds.0.lock().unwrap().len(), 2);
}

fn rule(path: &str, content: &str) -> crate::rules::RuleFile {
    crate::rules::RuleFile {
        path: path.to_owned(),
        kind: crate::rules::Kind::AutoMem,
        content: content.to_owned(),
        globs: None,
        parent: None,
    }
}

fn announced(
    layout: crate::instructions::Layout<'_>,
    files: &[crate::rules::RuleFile],
) -> Vec<Message> {
    let (text, data) = crate::instructions::announce_with(
        &[],
        files,
        crate::instructions::Reason::SessionStart,
        layout,
    )
    .unwrap();
    vec![Message::Attachment(AttachmentMessage {
        id: MessageId::new("first"),
        source: crate::instructions::SOURCE.to_owned(),
        text,
        data,
    })]
}

/// Node: a read error other than not-found keeps the announced text; only a missing file is announced as removed.
#[test]
fn an_unreadable_index_is_not_announced_as_removed() {
    let path = format!("{ROOT}/MEMORY.md");
    let history = announced(Default::default(), &[rule(&path, INDEX)]);
    let reason = crate::instructions::Reason::Compaction;
    let unreadable = [path.clone()];
    let kept = crate::instructions::announce_with(
        &history,
        &[],
        reason,
        crate::instructions::Layout {
            unreadable: &unreadable,
            index_as_context: false,
            js_trim: false,
        },
    );
    assert!(kept.is_none());
    let (text, data) =
        crate::instructions::announce_with(&history, &[], reason, Default::default()).unwrap();
    assert!(
        text.contains(&format!("Instructions no longer present: {path}")),
        "{text}"
    );
    assert_eq!(data["removed"][0], path);
}

#[tokio::test]
async fn an_unreadable_index_is_remembered_by_the_load_and_a_missing_one_is_not() {
    let run = setup(environment(), Roots::new(false, None));
    *run.flaky.broken.lock().unwrap() = true;
    let (_, attachments) = step(&run.context, &[human()]).await;
    assert!(instructions(&attachments).is_none());
    assert_eq!(
        run.context.rules.unreadable(&SessionId::new("s")),
        [format!("{ROOT}/MEMORY.md")]
    );
    assert!(run.seeds.0.lock().unwrap().is_empty());
    let absent = setup(MemoryEnvironment::new(facts()), Roots::new(false, None));
    step(&absent.context, &[human()]).await;
    assert!(
        absent
            .context
            .rules
            .unreadable(&SessionId::new("s"))
            .is_empty()
    );
}

/// The delta text does not depend on `memoryIndexAsContext` (Node `renderInstructionDelta` takes no flag), and the head
/// sentence is Node's.
#[test]
fn a_changed_index_is_the_same_delta_in_both_layouts() {
    let delta = golden(include_str!(
        "../../memory/tests/golden/instruction-delta.json"
    ));
    let node = delta["cases"][0]["content"].as_str().unwrap();
    let path = format!("{ROOT}/MEMORY.md");
    let changed = format!("{INDEX} - new");
    let mut texts = Vec::new();
    for as_context in [false, true] {
        let layout = crate::instructions::Layout {
            unreadable: &[],
            index_as_context: as_context,
            js_trim: false,
        };
        let history = announced(layout, &[rule(&path, INDEX)]);
        let (text, _) = crate::instructions::announce_with(
            &history,
            &[rule(&path, &changed)],
            crate::instructions::Reason::Compaction,
            layout,
        )
        .unwrap();
        texts.push(text);
    }
    assert_eq!(texts[0], texts[1]);
    let head = node.lines().next().unwrap();
    assert!(texts[0].starts_with(head), "{}", texts[0]);
    assert!(texts[0].contains(&format!(
        "Contents of {path} (user's auto-memory, persists across conversations):"
    )));
    let removed = delta["cases"][1]["content"].as_str().unwrap();
    assert!(removed.contains("Instructions no longer present: "));
}

#[tokio::test]
async fn the_compaction_restore_leaves_the_index_alone() {
    let run = setup(environment(), Roots::new(false, None));
    step(&run.context, &[human()]).await;
    let excluded = run.context.restore_exclusions(&request()).await;
    assert!(
        excluded.contains(&format!("{ROOT}/MEMORY.md")),
        "{excluded:?}"
    );
}

#[tokio::test]
async fn the_context_report_lists_the_sections_and_the_index_file() {
    let run = setup(environment(), Roots::new(false, None));
    let analysis = run.context.analysis(&request(), &[human()]).await.unwrap();
    let names: Vec<&str> = analysis
        .sections
        .iter()
        .map(|section| section.name)
        .collect();
    assert!(
        names.contains(&"Memory") && names.contains(&"Memory notes"),
        "{names:?}"
    );
    let file = analysis
        .memory_files
        .iter()
        .find(|file| file.kind == "AutoMem")
        .unwrap();
    assert_eq!(file.path, format!("{ROOT}/MEMORY.md"));
    assert_eq!(file.content, INDEX);
    // `/context` reads the index; it does not seed the read state.
    assert!(run.seeds.0.lock().unwrap().is_empty());
}

/// The auto profile (TUI, `-p`) is untouched: no notes section, `memory_lean` text.
#[tokio::test]
async fn the_auto_profile_keeps_its_own_text() {
    let env = Arc::new(MemoryEnvironment::new(facts()));
    let mut config = ContextConfig::new(Surface::Print);
    config.memory_dir = Some("/m/".to_owned());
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
        config,
    );
    let (system, _) = step(&context, &[human()]).await;
    let lean = rust_cli_prompts::texts::render(
        rust_cli_prompts::texts::memory_lean(),
        &[("memory_dir", "/m/")],
    );
    assert!(system.contains(&lean));
    assert!(!system.contains("# Memory, notes and feedback"));
}

fn sections_golden() -> Value {
    golden(include_str!(
        "../../memory/tests/golden/project-memory-sections.json"
    ))
}

fn auto_context(incognito: Option<IncognitoProfiles>) -> PromptAssembler {
    let env = Arc::new(MemoryEnvironment::new(facts()));
    let mut config = ContextConfig::new(Surface::Print);
    config.memory_dir = Some("/m/".to_owned());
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
        config,
    );
    match incognito {
        Some(profiles) => context.with_incognito(profiles),
        None => context,
    }
}

/// Node `builder.ts` pushes the finishing work and memory notes sections for every main session with the default
/// prompt, "even without a Memory directory" (`dynamic-sections.ts`); the desktop E2E needs the prompt to end with them.
#[tokio::test]
async fn a_memory_off_desktop_request_ends_with_nodes_finishing_work_and_notes_text() {
    let golden = sections_golden();
    let finishing = golden["finishing"].as_str().unwrap();
    let notes = golden["notes"].as_str().unwrap();
    for roots in [Roots::closed(), Roots::new(false, None)] {
        let run = setup_budget(environment(), roots, false);
        let (system, _) = step(&run.context, &[human()]).await;
        assert!(
            system.ends_with(&format!("\n\n{finishing}\n\n{notes}")),
            "{system}"
        );
    }
    // Node's order: Context management, Finishing work, Memory notes, then the token budget line.
    let run = setup(environment(), Roots::closed());
    let (system, _) = step(&run.context, &[human()]).await;
    let at = |text: &str| system.find(text).unwrap();
    assert!(at("# Context management") < at("# Finishing work"));
    assert!(at("# Finishing work") < at("# Memory, notes and feedback"));
    assert!(at("# Memory, notes and feedback") < at("tokens left</total_tokens>"));
}

#[tokio::test]
async fn subagent_and_side_requests_do_not_get_the_main_tail_or_the_project_memory() {
    let run = setup(environment(), Roots::new(false, None));
    // Warm the per-session cache with a main request first.
    step(&run.context, &[human()]).await;
    for source in [
        QuerySource::Subagent("Explore".to_owned()),
        QuerySource::Side(rust_cli_kernel_api::side_request::SideSource::SessionTitle),
    ] {
        let mut request = request();
        request.source = source.clone();
        let built = run.context.step(request, &[human()]).await.unwrap();
        let system: String = built
            .system
            .iter()
            .map(|block| block.text.as_str())
            .collect();
        assert!(!system.contains("# Memory\n"), "{source:?}");
        assert!(
            !system.contains("# Memory, notes and feedback"),
            "{source:?}"
        );
        assert!(!system.contains("# Finishing work"), "{source:?}");
    }
    assert_eq!(run.roots.asked.load(Ordering::SeqCst), 1);
}

/// The auto profile (TUI, `-p`) never sends Node's tail.
#[tokio::test]
async fn the_auto_profile_sends_no_finishing_work_section() {
    let (system, _) = step(&auto_context(None), &[human()]).await;
    assert!(!system.contains("# Finishing work"));
}

/// The Auto profile excludes its MEMORY.md from the post-compaction restore whatever the incognito profile says.
#[tokio::test]
async fn the_auto_profile_exclusion_does_not_depend_on_incognito() {
    let profiles = IncognitoProfiles::default();
    profiles.record(
        &SessionId::new("s"),
        Some(IncognitoProfile {
            memory: false,
            ..IncognitoProfile::LOCKDOWN
        }),
    );
    let excluded = auto_context(Some(profiles))
        .restore_exclusions(&request())
        .await;
    assert!(
        excluded.contains(&"/m/MEMORY.md".to_owned()),
        "{excluded:?}"
    );
}

/// Node `rereadInstructionSources`: a held file that cannot be read abandons the whole reread. After a compaction the
/// earlier announcement is gone from the window, so the previous snapshot is announced again.
#[tokio::test]
async fn an_unreadable_index_after_a_real_compaction_is_announced_from_the_previous_snapshot() {
    let run = setup(environment(), Roots::new(false, None));
    let (_, first) = step(&run.context, &[human()]).await;
    let first_text = instructions(&first).unwrap();
    let mut history = vec![human()];
    history.extend(first.into_iter().map(Message::Attachment));
    history.push(boundary());
    *run.flaky.broken.lock().unwrap() = true;
    let (_, after) = step(&run.context, &history).await;
    assert_eq!(instructions(&after), Some(first_text));
}

/// The compaction boundary rereads the file: the announcement after it carries the new text.
#[tokio::test]
async fn a_changed_index_after_a_real_compaction_is_announced_with_the_new_text() {
    let run = setup(environment(), Roots::new(false, None));
    let (_, first) = step(&run.context, &[human()]).await;
    let mut history = vec![human()];
    history.extend(first.into_iter().map(Message::Attachment));
    history.push(boundary());
    *run.flaky.replacement.lock().unwrap() = Some("- [New](new.md) \u{2014} fresh".to_owned());
    let (_, after) = step(&run.context, &history).await;
    assert!(instructions(&after).unwrap().contains("[New](new.md)"));
}

/// Node `unreadableInstructionPaths`: an instruction file that cannot be read is held back like the index. Held AGENTS.md
/// becomes unreadable, MEMORY.md changes, a compaction comes: the whole reread is abandoned, so the model keeps AGENTS.md and the
/// old index.
#[tokio::test]
async fn an_unreadable_held_agents_file_keeps_the_previous_snapshot_even_with_a_changed_index() {
    let env = environment().with_file("/work/repo/AGENTS.md", "Use tabs.");
    let run = setup(env, Roots::new(false, None));
    let (_, first) = step(&run.context, &[human()]).await;
    let first_text = instructions(&first).unwrap();
    assert!(first_text.contains("Use tabs."));
    let mut history = vec![human()];
    history.extend(first.into_iter().map(Message::Attachment));
    history.push(boundary());
    run.flaky
        .broken_files
        .lock()
        .unwrap()
        .push("/work/repo/AGENTS.md".to_owned());
    *run.flaky.replacement.lock().unwrap() = Some("- [New](new.md) \u{2014} fresh".to_owned());
    let (_, after) = step(&run.context, &history).await;
    assert_eq!(instructions(&after), Some(first_text));
}

/// The TUI and `-p` (no port) keep what they do today: an unreadable instruction file reads as absent.
#[tokio::test]
async fn without_the_project_profile_an_unreadable_instruction_file_still_reads_as_absent() {
    let env =
        Arc::new(MemoryEnvironment::new(facts()).with_file("/work/repo/AGENTS.md", "Use tabs."));
    let flaky = Arc::new(Flaky {
        inner: env.clone(),
        broken: Mutex::new(false),
        replacement: Mutex::new(None),
        broken_files: Mutex::new(Vec::new()),
    });
    let context = PromptAssembler::new(
        ContextPorts {
            info: env.clone(),
            files: flaky.clone(),
            shell: env.clone(),
            git: env,
            clock: Arc::new(FixedClock(1_792_224_000_000)),
            ids: Arc::new(SequentialIds::default()),
            listings: Arc::new(NoListings),
        },
        ContextConfig::new(Surface::Print),
    );
    let (_, first) = step(&context, &[human()]).await;
    assert!(instructions(&first).unwrap().contains("Use tabs."));
    let mut history = vec![human()];
    history.extend(first.into_iter().map(Message::Attachment));
    history.push(boundary());
    flaky
        .broken_files
        .lock()
        .unwrap()
        .push("/work/repo/AGENTS.md".to_owned());
    let (_, after) = step(&context, &history).await;
    assert!(instructions(&after).is_none(), "{after:?}");
}
