//! `/context` 的分析（context-usage.md §2–§4）：经内核 API 调用，各部分的本地估算（工作线 F93 起不发计数）与会话的
//! 用量锚点。模型端口用脚本模型的替身（不连真实服务）；F93 删掉模型端口的计数之后，“不发计数”由类型保证。
use std::sync::Arc;

use rust_cli_base::models::OPUS_5_5;
use rust_cli_kernel_api::context_usage::{ContextUsageQuery, UsageCategory};
use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{CommandId, EnvironmentId};
use rust_cli_kernel_api::model::{ModelError, ModelEvent, ModelSelection};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::session_api::{
    Command, CommandEnvelope, CreateSession, Delivery, Kernel, KernelEvent,
};
use rust_cli_kernel_api::testing::{
    FixedClock, MemoryStore, ScriptedModel, SequentialIds, UnusedEnvironment, environments,
    text_response,
};

use crate::{Defaults, LocalKernel, Ports};

/// Anthropic 的有卡片的模型：窗口按卡片是 1,000,000（下面的窗口与缓冲按它算；卡片的窗口只给有卡片的模型）。
fn carded() -> ModelSelection {
    ModelSelection::new("anthropic".to_owned(), OPUS_5_5.to_owned())
}

fn workspace() -> WorkspaceRef {
    WorkspaceRef {
        environment: EnvironmentId::new("local"),
        root: EnvPath::new("/Users/dev/project"),
    }
}

fn setup(model: Arc<ScriptedModel>) -> LocalKernel {
    let store = Arc::new(MemoryStore::default());
    LocalKernel::new(
        Ports {
            model,
            environments: environments(Arc::new(UnusedEnvironment)),
            store: store.clone(),
            artifacts: store,
            clock: Arc::new(FixedClock(1_000)),
            ids: Arc::new(SequentialIds::default()),
        },
        Defaults {
            selection: carded().into(),
            mode: PermissionMode::Default,
            max_turns: None,
            search_tools: false,
            task_tools: None,
            limits: Default::default(),
        },
    )
}

fn counting(responses: Vec<Vec<Result<ModelEvent, ModelError>>>) -> Arc<ScriptedModel> {
    Arc::new(ScriptedModel::new(responses))
}

fn query(session: Option<rust_cli_kernel_api::ids::SessionId>) -> ContextUsageQuery {
    ContextUsageQuery {
        session,
        workspace: workspace(),
        selection: carded(),
        mode: PermissionMode::Default,
        execution_worktree: None,
    }
}

fn find<'a>(categories: &'a [UsageCategory], name: &str) -> Option<&'a UsageCategory> {
    categories.iter().find(|category| category.name == name)
}

/// 工作线 F93（context-usage.md §3、D13，用户决定 2026-10-24）：`/context` 不发 count_tokens，各部分是本地估算（同一份
/// 输入两次结果相同，不靠缓存）。修改前每部分各发一次计数（MCP 与消息各一次 `foo`、Skill、列出的与每个延迟的内置工具、
/// system prompt 的每段），数字取计数接口的结果；那时这里的替身答得出计数、并断言一次也没有调用（删掉模型端口的计数之后
/// 由类型保证）。
#[tokio::test]
async fn context_usage_sends_no_count_requests() {
    let model = counting(Vec::new());
    let kernel = setup(model);
    let usage = kernel.context_usage(query(None)).await.unwrap();
    for name in ["System prompt", "System tools", "System tools (deferred)"] {
        assert!(find(&usage.categories, name).is_some(), "{name}");
    }
    // 消息为空：估算为 0，不列出（修改前取计数接口给 `foo` 的数）。
    assert!(find(&usage.categories, "Messages").is_none());
    assert_eq!(usage.raw_max_tokens, 1_000_000);
    assert_eq!(
        find(&usage.categories, "Autocompact buffer")
            .unwrap()
            .tokens,
        33_000
    );
    let again = kernel.context_usage(query(None)).await.unwrap();
    assert_eq!(again, usage);
}

/// 会话里有带用量的响应：消息按锚点测量，不再计数消息。
#[tokio::test]
async fn a_session_with_usage_measures_messages_from_the_anchor() {
    let model = counting(vec![text_response(&["hi"])]);
    let kernel = setup(model.clone());
    let id = kernel
        .create_session(CreateSession {
            id: None,
            workspace: workspace(),
            selection: carded(),
            mode: PermissionMode::Default,
            plan: false,
            incognito: None,
        })
        .await
        .unwrap();
    let session = kernel.open_session(&id).await.unwrap();
    let mut events = session.subscribe(Some(0));
    session
        .send(CommandEnvelope {
            id: CommandId::new("submit"),
            command: Command::Submit {
                text: "hello".to_owned(),
                attachments: Vec::new(),
                delivery: Delivery::Queue,
            },
        })
        .await;
    while let Some(event) = futures_util::StreamExt::next(&mut events).await {
        if matches!(event.event, KernelEvent::TurnFinished { .. }) {
            break;
        }
    }
    let usage = kernel.context_usage(query(Some(id))).await.unwrap();
    assert!(usage.total_tokens > 0);
    assert!(find(&usage.categories, "Free space").is_some());
    // 明细（context-usage.md §3.1）：每个列表的和等于它的类别；消息按锚点测得的数分到种类。
    let tokens = |name: &str| find(&usage.categories, name).map_or(0, |category| category.tokens);
    let sum = |values: Vec<u64>| values.into_iter().sum::<u64>();
    assert_eq!(
        sum(usage
            .prompt_sections
            .iter()
            .map(|section| section.tokens)
            .collect()),
        tokens("System prompt")
    );
    assert_eq!(usage.prompt_sections[0].name, "Core instructions");
    assert_eq!(
        sum(usage.system_tools.iter().map(|tool| tool.tokens).collect()),
        tokens("System tools")
    );
    assert_eq!(
        sum(usage
            .deferred_tools
            .iter()
            .map(|tool| tool.tokens)
            .collect()),
        tokens("System tools (deferred)")
    );
    assert!(tokens("Messages") > 0);
    assert_eq!(
        sum(usage.messages.iter().map(|kind| kind.tokens).collect()),
        tokens("Messages")
    );
    let kinds: Vec<&str> = usage
        .messages
        .iter()
        .map(|kind| kind.kind.as_str())
        .collect();
    assert!(
        kinds.contains(&"Your messages") && kinds.contains(&"Replies"),
        "{kinds:?}"
    );
}

/// Fork (specs/fork-rust-agent-parity.md, "Incognito sessions"): `/context` counts the session's tools, so a session
/// whose profile removes the automation tools does not list them; a normal session does.
#[tokio::test]
async fn context_usage_counts_only_the_tools_an_incognito_session_keeps() {
    let kernel = setup(counting(Vec::new()));
    let create = |incognito| CreateSession {
        id: None,
        workspace: workspace(),
        selection: carded(),
        mode: PermissionMode::Default,
        plan: false,
        incognito,
    };
    let normal = kernel.create_session(create(None)).await.unwrap();
    let locked = kernel
        .create_session(create(Some(
            rust_cli_kernel_api::incognito::IncognitoProfile::LOCKDOWN,
        )))
        .await
        .unwrap();
    let names = |usage: &rust_cli_kernel_api::context_usage::ContextUsage| -> Vec<String> {
        usage
            .system_tools
            .iter()
            .chain(&usage.deferred_tools)
            .map(|tool| tool.name.clone())
            .collect()
    };
    let cron = rust_cli_kernel_api::tool_names::CRON_CREATE;
    let normal = names(&kernel.context_usage(query(Some(normal))).await.unwrap());
    assert!(normal.iter().any(|name| name == cron), "{normal:?}");
    let locked = names(&kernel.context_usage(query(Some(locked))).await.unwrap());
    assert!(!locked.iter().any(|name| name == cron), "{locked:?}");
}

struct HostLocal;

#[async_trait::async_trait]
impl rust_cli_kernel_api::tool_search_mode::ToolSearchModeSource for HostLocal {
    async fn read(
        &self,
        _session: &rust_cli_kernel_api::ids::SessionId,
    ) -> Result<rust_cli_prompts::models::HostToolSearchMode, String> {
        Ok(rust_cli_prompts::models::HostToolSearchMode::Local)
    }
}

/// specs/fork-rust-tool-search-mode.md (Node `preview.ts`): the first `/context` of a session reads the Host's mode before it
/// takes the tool snapshot. Before the fix the snapshot came first and the session still looked off, so the preview
/// counted a request the first run would not send.
#[tokio::test]
async fn the_first_context_preview_counts_the_hosts_local_mode() {
    let store = Arc::new(MemoryStore::default());
    let kernel = LocalKernel::with_extensions(
        Ports {
            model: counting(Vec::new()),
            environments: environments(Arc::new(UnusedEnvironment)),
            store: store.clone(),
            artifacts: store,
            clock: Arc::new(FixedClock(1_000)),
            ids: Arc::new(SequentialIds::default()),
        },
        Defaults {
            selection: carded().into(),
            mode: PermissionMode::Default,
            max_turns: None,
            search_tools: false,
            task_tools: None,
            limits: Default::default(),
        },
        crate::ContextConfig::new(crate::Surface::Print),
        crate::CompactConfig::default(),
        Arc::new(rust_cli_agents::MemoryTaskLists::default()),
        crate::Extensions {
            tool_search_modes: Some(Arc::new(
                rust_cli_kernel_api::tool_search_mode::ToolSearchModes::new(Arc::new(HostLocal)),
            )),
            ..crate::Extensions::none()
        },
    );
    let id = kernel
        .create_session(CreateSession {
            id: None,
            workspace: workspace(),
            selection: carded(),
            mode: PermissionMode::Default,
            plan: false,
            incognito: None,
        })
        .await
        .unwrap();
    let usage = kernel.context_usage(query(Some(id))).await.unwrap();
    let listed: Vec<&str> = usage
        .system_tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(listed.contains(&"LocalToolSearch"), "{listed:?}");
    assert!(listed.contains(&"DeferredToolCall"), "{listed:?}");
}
