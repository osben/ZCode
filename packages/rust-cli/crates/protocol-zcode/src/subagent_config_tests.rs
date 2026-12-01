//! The Host's subagent snapshot (specs/fork-rust-subagent-runtime-config.md, rules 1, 2 and 8): the gate, the read
//! request, the reply's validation and its mapping.
use std::sync::Arc;
use std::time::Duration;

use rust_cli_base::TaskScope;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::subagent_config::{
    ProfileSource, SubagentConfigSource, SubagentProfile, SubagentSnapshot,
};
use rust_cli_kernel_api::testing::FixedClock;
use rust_cli_protocol_core::connection::{self, Options, Reply, Service};
use rust_cli_protocol_core::rpc::RpcError;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex};

use super::*;

const SESSION: &str = "sess_root";
const WORKSPACE: &str = "/Users/dev/repo";

struct Nothing;

#[async_trait::async_trait]
impl Service for Nothing {
    async fn request(&self, method: &str, _params: Value) -> Result<Reply, RpcError> {
        Err(RpcError::method_not_found(method))
    }
}

/// The Host double: reads the agent's reverse requests; the test decides the replies.
struct Host {
    write: DuplexStream,
    lines: Lines<BufReader<DuplexStream>>,
}

impl Host {
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .expect("the agent sent a request")
            .unwrap()
            .expect("the connection is open");
        serde_json::from_str(&line).unwrap()
    }

    async fn answer(&mut self, request: &Value, result: Value) {
        let reply = json!({"id": request["id"], "result": result});
        self.write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn fail(&mut self, request: &Value, code: i64) {
        let reply = json!({"id": request["id"], "error": {"code": code, "message": "no"}});
        self.write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    }

    /// Answer the gate with the flag on and return the read request that follows.
    async fn open_gate(&mut self) -> Value {
        let gate = self.next().await;
        assert_eq!(gate["method"], PREFERENCES);
        self.answer(&gate, preferences(Some(true))).await;
        let read = self.next().await;
        assert_eq!(read["method"], READ);
        read
    }
}

fn preferences(enabled: Option<bool>) -> Value {
    let mut result = json!({"nativeSearchEnhancementsEnabled": false});
    if let Some(enabled) = enabled {
        result["subagentRuntimeConfigEnabled"] = json!(enabled);
    }
    result
}

fn connect() -> (Arc<HostSubagentConfig>, Host, TaskScope) {
    let scope = TaskScope::root("test", |_| {});
    let (host_out, agent_in) = duplex(1 << 20);
    let (agent_out, host_in) = duplex(1 << 20);
    let (peer, _writer) = connection::start(agent_out, &scope.spawner(), Options::default());
    drop(scope.spawner().spawn(
        "serve",
        connection::serve(
            BufReader::new(agent_in),
            peer.clone(),
            Arc::new(Nothing),
            scope.spawner(),
            Options::default(),
        ),
    ));
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(1))));
    context.register(SESSION, WORKSPACE);
    let source = Arc::new(HostSubagentConfig::with_limit(
        context,
        Duration::from_millis(500),
    ));
    let host = Host {
        write: host_out,
        lines: BufReader::new(host_in).lines(),
    };
    (source, host, scope)
}

/// Like [`connect`], with a Host that promised the attach acknowledgement (`ZCODE_HOST_ATTACH_ACK=1`).
fn connect_attached(limit: Duration) -> (Arc<HostSubagentConfig>, Host, TaskScope) {
    let scope = TaskScope::root("test", |_| {});
    let (host_out, agent_in) = duplex(1 << 20);
    let (agent_out, host_in) = duplex(1 << 20);
    let (peer, _writer) = connection::start(agent_out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(1))));
    context.expect_host_attach();
    drop(scope.spawner().spawn(
        "serve",
        crate::attach::serve_attached(
            BufReader::new(agent_in),
            context.clone(),
            Arc::new(Nothing),
            scope.spawner(),
            Options::default(),
        ),
    ));
    context.register(SESSION, WORKSPACE);
    let source = Arc::new(HostSubagentConfig::with_limit(context, limit));
    let host = Host {
        write: host_out,
        lines: BufReader::new(host_in).lines(),
    };
    (source, host, scope)
}

fn reading(
    source: &Arc<HostSubagentConfig>,
) -> tokio::task::JoinHandle<Result<Option<SubagentSnapshot>, String>> {
    let source = source.clone();
    tokio::spawn(async move { source.read(&SessionId::new(SESSION)).await })
}

fn workspace() -> Value {
    json!({"workspacePath": WORKSPACE, "workspaceKey": WORKSPACE})
}

/// Rules 1 and 2: the gate asks once with the root session, the scope and the workspace; the read carries the root
/// session and the workspace; a `ready` reply maps to the snapshot with full selections.
#[tokio::test]
async fn an_open_gate_reads_and_maps_the_ready_snapshot() {
    let (source, mut host, _scope) = connect();
    let asking = reading(&source);
    let gate = host.next().await;
    assert_eq!(gate["method"], PREFERENCES);
    assert_eq!(
        gate["params"],
        json!({"sessionId": SESSION, "scope": "runtime-materialization", "workspace": workspace()})
    );
    host.answer(&gate, preferences(Some(true))).await;
    let read = host.next().await;
    assert_eq!(read["method"], READ);
    assert_eq!(
        read["params"],
        json!({"sessionId": SESSION, "workspace": workspace()})
    );
    host.answer(
        &read,
        json!({
            "kind": "ready",
            "profiles": [
                {
                    "name": "reviewer",
                    "description": "Reviews.",
                    "source": "user",
                    "systemPrompt": "You review.",
                    "path": "/Users/dev/.zcode/agents/reviewer.md",
                    "color": "red",
                    "modelSelection": {"providerId": "custom-openai", "modelId": "gpt-x",
                        "options": {"reasoningLevel": "high"}},
                    "background": true,
                    "permissionMode": "acceptEdits",
                    "maxTurns": 3,
                    "tools": ["Read"],
                    "disallowedTools": ["Bash"],
                    "skills": ["s"],
                    "mcpServers": ["docs"],
                    "injectAgentsMd": false,
                },
                {"name": "plain", "description": "", "source": "project", "systemPrompt": ""},
            ],
            "builtInModelSelectionOverrides": {
                "Explore": {"providerId": "zai", "modelId": "glm-5.3"},
            },
            "builtInModelInheritParent": ["general-purpose", "general-purpose"],
            "pluginAgentModelSelectionOverrides": {
                "plugin:kit@market:review": {"providerId": "zai", "modelId": "glm-5.3-air",
                    "options": {"reasoningLevel": "low"}},
            },
        }),
    )
    .await;
    let snapshot = asking.await.unwrap().expect("read").expect("offered");
    let mut selection = ModelSelection::new("custom-openai", "gpt-x");
    selection.reasoning = Some("high".to_owned());
    assert_eq!(
        snapshot,
        SubagentSnapshot::Ready {
            profiles: vec![
                SubagentProfile {
                    name: "reviewer".to_owned(),
                    description: "Reviews.".to_owned(),
                    source: ProfileSource::User,
                    system_prompt: "You review.".to_owned(),
                    selection: Some(selection),
                    tools: Some(vec!["Read".to_owned()]),
                    disallowed_tools: vec!["Bash".to_owned()],
                    max_turns: Some(3),
                    background: true,
                    permission_mode: Some(PermissionMode::AcceptEdits),
                    inject_agents_md: false,
                    mcp_servers: Some(vec!["docs".to_owned()]),
                    skills: Some(vec!["s".to_owned()]),
                    memory: None,
                },
                SubagentProfile {
                    name: "plain".to_owned(),
                    description: String::new(),
                    source: ProfileSource::Project,
                    system_prompt: String::new(),
                    selection: None,
                    tools: None,
                    disallowed_tools: Vec::new(),
                    max_turns: None,
                    background: false,
                    permission_mode: None,
                    inject_agents_md: true,
                    mcp_servers: None,
                    skills: None,
                    memory: None,
                },
            ],
            explore: Some(ModelSelection::new("zai", "glm-5.3")),
            general_purpose: None,
            inherit_parent: vec!["general-purpose".to_owned()],
            plugins: [(
                "plugin:kit@market:review".to_owned(),
                ModelSelection {
                    reasoning: Some("low".to_owned()),
                    ..ModelSelection::new("zai", "glm-5.3-air")
                },
            )]
            .into(),
        }
    );

    // The gate is remembered: the next read sends only the read request.
    let asking = reading(&source);
    let read = host.next().await;
    assert_eq!(read["method"], READ);
    host.answer(&read, json!({"kind": "built-in-fallback"}))
        .await;
    assert_eq!(
        asking.await.unwrap(),
        Ok(Some(SubagentSnapshot::BuiltInFallback))
    );
}

/// Rule 1: `-32601` and `-32020` close the gate for good; a gate without the flag (a desktop-attached remote Host)
/// is closed too.
#[tokio::test]
async fn a_host_without_the_feature_closes_the_gate_once() {
    for code in [-32601, -32020] {
        let (source, mut host, _scope) = connect();
        let asking = reading(&source);
        let gate = host.next().await;
        host.fail(&gate, code).await;
        assert_eq!(asking.await.unwrap(), Ok(None), "{code}");
        // Remembered: no request at all.
        assert_eq!(source.read(&SessionId::new(SESSION)).await, Ok(None));
    }
    for enabled in [None, Some(false)] {
        let (source, mut host, _scope) = connect();
        let asking = reading(&source);
        let gate = host.next().await;
        host.answer(&gate, preferences(enabled)).await;
        assert_eq!(asking.await.unwrap(), Ok(None), "{enabled:?}");
        assert_eq!(source.read(&SessionId::new(SESSION)).await, Ok(None));
    }
}

/// Rule 1: another gate error, or no reply in time, fails the read and is not remembered.
#[tokio::test]
async fn a_failed_gate_fails_the_read_and_asks_again() {
    let (source, mut host, _scope) = connect();
    let asking = reading(&source);
    let gate = host.next().await;
    host.fail(&gate, -32603).await;
    assert!(asking.await.unwrap().is_err());
    let asking = reading(&source);
    let gate = host.next().await;
    assert_eq!(gate["method"], PREFERENCES);
    // No reply: the limit fails the read.
    assert!(asking.await.unwrap().is_err());
    let asking = reading(&source);
    let read = host.open_gate().await;
    host.answer(&read, json!({"kind": "built-in-fallback"}))
        .await;
    assert_eq!(
        asking.await.unwrap(),
        Ok(Some(SubagentSnapshot::BuiltInFallback))
    );
}

/// Rule 2: an invalid reply, a `built-in` profile and a failed or late read fail the read.
#[tokio::test]
async fn an_invalid_or_failed_read_fails() {
    let invalid = [
        json!({"kind": "ready"}),
        json!({"kind": "ready", "profiles": [], "builtInModelSelectionOverrides": {},
            "pluginAgentModelSelectionOverrides": {}, "extra": 1}),
        json!({"kind": "built-in-fallback", "profiles": []}),
        // Upstream 4.1.2 `builtInModelInheritParent` is an array of the two built-in names.
        json!({"kind": "ready", "profiles": [], "builtInModelSelectionOverrides": {},
            "builtInModelInheritParent": ["Plan"], "pluginAgentModelSelectionOverrides": {}}),
        json!({"kind": "ready", "profiles": [], "builtInModelSelectionOverrides": {},
            "builtInModelInheritParent": "Explore", "pluginAgentModelSelectionOverrides": {}}),
        json!({"kind": "ready", "profiles": [{"name": "Explore", "description": "", "source": "built-in",
            "systemPrompt": ""}], "builtInModelSelectionOverrides": {},
            "pluginAgentModelSelectionOverrides": {}}),
    ];
    for reply in invalid {
        let (source, mut host, _scope) = connect();
        let asking = reading(&source);
        let read = host.open_gate().await;
        host.answer(&read, reply.clone()).await;
        assert!(asking.await.unwrap().is_err(), "{reply}");
    }
    let (source, mut host, _scope) = connect();
    let asking = reading(&source);
    let read = host.open_gate().await;
    host.fail(&read, -32603).await;
    assert!(asking.await.unwrap().is_err());
    let asking = reading(&source);
    let read = host.next().await;
    assert_eq!(read["method"], READ);
    assert!(asking.await.unwrap().is_err());
}

/// A session this agent did not open has no workspace to send: the read fails before any request.
#[tokio::test]
async fn an_unknown_session_fails_without_a_request() {
    let (source, _host, _scope) = connect();
    assert!(source.read(&SessionId::new("sess_other")).await.is_err());
}

/// Rule 11: a released session's gate is forgotten, so its next read asks the gate again.
#[tokio::test]
async fn a_released_session_asks_the_gate_again() {
    let (source, mut host, _scope) = connect();
    for _ in 0..2 {
        let asking = reading(&source);
        let read = host.open_gate().await;
        host.answer(&read, json!({"kind": "built-in-fallback"}))
            .await;
        assert_eq!(
            asking.await.unwrap(),
            Ok(Some(SubagentSnapshot::BuiltInFallback))
        );
        source.forget(&SessionId::new(SESSION));
    }
}

/// Review 11: a Host that promised the attach acknowledgement drops reverse requests sent before it; like the
/// credential cipher, the gate request waits for the acknowledgement inside the same bound.
#[tokio::test]
async fn the_gate_waits_for_a_late_attach_ack() {
    let (source, mut host, _scope) = connect_attached(Duration::from_secs(5));
    let asking = reading(&source);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), host.lines.next_line())
            .await
            .is_err(),
        "nothing is sent before the acknowledgement"
    );
    let ack =
        json!({"method": crate::attach::HOST_ATTACHED, "params": {"credentialCipher": false}});
    host.write
        .write_all(format!("{ack}\n").as_bytes())
        .await
        .unwrap();
    let read = host.open_gate().await;
    host.answer(&read, json!({"kind": "built-in-fallback"}))
        .await;
    assert_eq!(
        asking.await.unwrap(),
        Ok(Some(SubagentSnapshot::BuiltInFallback))
    );
}

/// Review 11: no acknowledgement within the bound: nothing reaches the Host, and the error names the attach.
#[tokio::test]
async fn a_missing_attach_ack_fails_with_its_own_error() {
    let (source, mut host, _scope) = connect_attached(Duration::from_millis(100));
    let error = reading(&source).await.unwrap().unwrap_err();
    assert_eq!(
        error,
        "the host did not acknowledge the attach in time before session/requestRuntimePreferences"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), host.lines.next_line())
            .await
            .is_err(),
        "nothing reached the Host"
    );
}

/// Review 4: a Host error keeps its message next to the code.
#[tokio::test]
async fn a_host_error_keeps_its_message() {
    let (source, mut host, _scope) = connect();
    let asking = reading(&source);
    let gate = host.next().await;
    host.fail(&gate, -32603).await;
    assert_eq!(
        asking.await.unwrap(),
        Err("session/requestRuntimePreferences failed (JSON-RPC error -32603: no)".to_owned())
    );
    let asking = reading(&source);
    let read = host.open_gate().await;
    host.fail(&read, -32603).await;
    assert_eq!(
        asking.await.unwrap(),
        Err("subagents/readRuntimeConfig failed (JSON-RPC error -32603: no)".to_owned())
    );
}

/// Review 5: Node's `modelSelectionSchema` trims and then requires a non-empty id, so a blank id fails the reply.
#[tokio::test]
async fn a_blank_selection_id_fails_the_reply() {
    let blank = json!({"providerId": "  ", "modelId": "m"});
    let profile = json!({"name": "reviewer", "description": "", "source": "user", "systemPrompt": "",
        "modelSelection": {"providerId": "p", "modelId": " \t"}});
    for reply in [
        json!({"kind": "ready", "profiles": [profile], "builtInModelSelectionOverrides": {},
            "pluginAgentModelSelectionOverrides": {}}),
        json!({"kind": "ready", "profiles": [], "builtInModelSelectionOverrides": {"Explore": blank},
            "pluginAgentModelSelectionOverrides": {}}),
        json!({"kind": "ready", "profiles": [], "builtInModelSelectionOverrides": {},
            "pluginAgentModelSelectionOverrides": {"plugin:p:a": blank}}),
    ] {
        let (source, mut host, _scope) = connect();
        let asking = reading(&source);
        let read = host.open_gate().await;
        host.answer(&read, reply.clone()).await;
        let error = asking.await.unwrap().unwrap_err();
        assert!(
            error.starts_with("invalid subagents/readRuntimeConfig reply"),
            "{reply}: {error}"
        );
    }
}

/// Review 6: a `maxTurns` above `u32::MAX` keeps a limit (the largest), not none.
#[tokio::test]
async fn a_huge_max_turns_is_clamped() {
    let (source, mut host, _scope) = connect();
    let asking = reading(&source);
    let read = host.open_gate().await;
    host.answer(
        &read,
        json!({"kind": "ready", "profiles": [{"name": "reviewer", "description": "", "source": "user",
            "systemPrompt": "", "maxTurns": 1_u64 << 40}], "builtInModelSelectionOverrides": {},
            "pluginAgentModelSelectionOverrides": {}}),
    )
    .await;
    let Ok(Some(SubagentSnapshot::Ready { profiles, .. })) = asking.await.unwrap() else {
        panic!("a ready snapshot");
    };
    assert_eq!(profiles[0].max_turns, Some(u32::MAX));
}

fn tool_search(source: &Arc<HostSubagentConfig>) -> HostToolSearchSource {
    HostToolSearchSource::new(source.preferences())
}

fn reading_mode(
    source: HostToolSearchSource,
) -> tokio::task::JoinHandle<Result<HostToolSearchMode, String>> {
    tokio::spawn(async move { source.read(&SessionId::new(SESSION)).await })
}

/// specs/fork-rust-tool-search-mode.md: the Host's `toolSearchMode` comes from the same preferences answer as the subagent
/// gate, so one request serves both and the answer is remembered for the root session.
#[tokio::test]
async fn one_preferences_request_feeds_the_gate_and_the_tool_search_mode() {
    for (wire, expected) in [
        (json!("local"), HostToolSearchMode::Local),
        (json!("auto"), HostToolSearchMode::Auto),
        (json!("off"), HostToolSearchMode::Off),
    ] {
        let (source, mut host, _scope) = connect();
        let mode = tool_search(&source);
        let asking = reading_mode(tool_search(&source));
        let request = host.next().await;
        assert_eq!(request["method"], PREFERENCES);
        let mut answer = preferences(Some(true));
        answer["toolSearchMode"] = wire;
        host.answer(&request, answer).await;
        assert_eq!(asking.await.unwrap(), Ok(expected));
        // No second request: the gate and the mode read the remembered answer.
        assert_eq!(mode.read(&SessionId::new(SESSION)).await, Ok(expected));
        let snapshot = reading(&source);
        let snapshot_request = host.next().await;
        assert_eq!(
            snapshot_request["method"], READ,
            "the gate was already open"
        );
        host.answer(&snapshot_request, json!({"kind": "built-in-fallback"}))
            .await;
        assert!(snapshot.await.unwrap().is_ok());
    }
}

/// A Host that does not send the field (an unsynced Host) is off, as Node's shared default.
#[tokio::test]
async fn an_absent_tool_search_mode_is_off() {
    let (source, mut host, _scope) = connect();
    let asking = reading_mode(tool_search(&source));
    let request = host.next().await;
    host.answer(&request, preferences(None)).await;
    assert_eq!(asking.await.unwrap(), Ok(HostToolSearchMode::Off));
}

/// -32601 and -32020 mean "off" (Node's compatibility fallback); another error fails the read and is not remembered.
#[tokio::test]
async fn a_host_without_the_preferences_means_off_and_another_error_fails() {
    for code in [-32601, -32020] {
        let (source, mut host, _scope) = connect();
        let asking = reading_mode(tool_search(&source));
        let request = host.next().await;
        host.fail(&request, code).await;
        assert_eq!(asking.await.unwrap(), Ok(HostToolSearchMode::Off), "{code}");
    }
    let (source, mut host, _scope) = connect();
    let asking = reading_mode(tool_search(&source));
    let request = host.next().await;
    host.fail(&request, -32603).await;
    assert!(asking.await.unwrap().is_err());
    // Not remembered: the next read asks again.
    let asking = reading_mode(tool_search(&source));
    let again = host.next().await;
    assert_eq!(again["method"], PREFERENCES);
    host.answer(&again, preferences(None)).await;
    assert_eq!(asking.await.unwrap(), Ok(HostToolSearchMode::Off));
}

/// A value outside `auto | local | off` fails the reply's validation (the generated inbound schema), so the run fails.
#[tokio::test]
async fn an_unknown_tool_search_mode_fails_the_reply() {
    let (source, mut host, _scope) = connect();
    let asking = reading_mode(tool_search(&source));
    let request = host.next().await;
    let mut answer = preferences(None);
    answer["toolSearchMode"] = json!("native");
    host.answer(&request, answer).await;
    let error = asking.await.unwrap().unwrap_err();
    assert!(
        error.starts_with("invalid session/requestRuntimePreferences reply"),
        "{error}"
    );
}

fn memory(source: &Arc<HostSubagentConfig>) -> HostProjectMemorySource {
    HostProjectMemorySource::new(source.preferences())
}

fn reading_memory(
    source: HostProjectMemorySource,
) -> tokio::task::JoinHandle<Result<HostMemory, String>> {
    tokio::spawn(async move { source.read(&SessionId::new(SESSION)).await })
}

/// specs/fork-rust-project-memory.md slice 1: `memoryEnabled` and `memoryIndexAsContext` come from the same preferences
/// answer as the subagent gate and the tool-search mode, so one request serves all three.
#[tokio::test]
async fn one_preferences_request_feeds_the_memory_switch_too() {
    for (enabled, index) in [(true, true), (true, false), (false, true), (false, false)] {
        let (source, mut host, _scope) = connect();
        let asking = reading_memory(memory(&source));
        let request = host.next().await;
        assert_eq!(request["method"], PREFERENCES);
        let mut answer = preferences(Some(true));
        answer["memoryEnabled"] = json!(enabled);
        answer["memoryIndexAsContext"] = json!(index);
        answer["toolSearchMode"] = json!("local");
        host.answer(&request, answer).await;
        let expected = HostMemory {
            enabled,
            index_as_context: index,
        };
        assert_eq!(asking.await.unwrap(), Ok(expected));
        // No second request: the memory reader, the tool-search reader and the subagent gate share the answer.
        assert_eq!(
            memory(&source).read(&SessionId::new(SESSION)).await,
            Ok(expected)
        );
        assert_eq!(
            tool_search(&source).read(&SessionId::new(SESSION)).await,
            Ok(HostToolSearchMode::Local)
        );
        let snapshot = reading(&source);
        let snapshot_request = host.next().await;
        assert_eq!(
            snapshot_request["method"], READ,
            "the gate was already open"
        );
        host.answer(&snapshot_request, json!({"kind": "built-in-fallback"}))
            .await;
        assert!(snapshot.await.unwrap().is_ok());
    }
}

/// An absent field is off (the schema default and Node's product default).
#[tokio::test]
async fn an_absent_memory_switch_is_off() {
    let (source, mut host, _scope) = connect();
    let asking = reading_memory(memory(&source));
    let request = host.next().await;
    host.answer(&request, preferences(None)).await;
    assert_eq!(asking.await.unwrap(), Ok(HostMemory::default()));
}

/// -32601 and -32020 mean off (Node's compatibility fallback); another error fails the read.
#[tokio::test]
async fn a_host_without_the_preferences_means_memory_off() {
    for code in [-32601, -32020] {
        let (source, mut host, _scope) = connect();
        let asking = reading_memory(memory(&source));
        let request = host.next().await;
        host.fail(&request, code).await;
        assert_eq!(asking.await.unwrap(), Ok(HostMemory::default()), "{code}");
    }
    let (source, mut host, _scope) = connect();
    let asking = reading_memory(memory(&source));
    let request = host.next().await;
    host.fail(&request, -32603).await;
    assert!(asking.await.unwrap().is_err());
}

/// Node's zod schema takes a boolean only, so any other type fails the reply and the run (not "off").
#[tokio::test]
async fn a_non_boolean_memory_switch_fails_the_reply() {
    for (field, value) in [
        ("memoryEnabled", json!("true")),
        ("memoryEnabled", json!(1)),
        ("memoryEnabled", json!(null)),
        ("memoryIndexAsContext", json!("yes")),
    ] {
        let (source, mut host, _scope) = connect();
        let asking = reading_memory(memory(&source));
        let request = host.next().await;
        let mut answer = preferences(None);
        answer[field] = value.clone();
        host.answer(&request, answer).await;
        let error = asking.await.unwrap().unwrap_err();
        assert!(
            error.starts_with("invalid session/requestRuntimePreferences reply"),
            "{field} {value}: {error}"
        );
    }
}

/// Node derives every startup field from one response. The memory reader, the tool-search reader and the subagent gate
/// asking at the same time share one in-flight request and the same answer.
#[tokio::test]
async fn concurrent_readers_share_one_request_and_one_answer() {
    let (source, mut host, _scope) = connect();
    let memory_reader = reading_memory(memory(&source));
    let mode_reader = reading_mode(tool_search(&source));
    let gate_reader = reading(&source);
    let request = host.next().await;
    assert_eq!(request["method"], PREFERENCES);
    let mut answer = preferences(Some(true));
    answer["memoryEnabled"] = json!(true);
    answer["toolSearchMode"] = json!("local");
    host.answer(&request, answer).await;
    assert_eq!(
        memory_reader.await.unwrap(),
        Ok(HostMemory {
            enabled: true,
            index_as_context: false
        })
    );
    assert_eq!(mode_reader.await.unwrap(), Ok(HostToolSearchMode::Local));
    // The subagent gate opened by the same answer sends its snapshot request, and no second preferences request came.
    let next = host.next().await;
    assert_eq!(next["method"], READ);
    host.answer(&next, json!({"kind": "built-in-fallback"}))
        .await;
    assert!(gate_reader.await.unwrap().is_ok());
}

/// Node takes a fresh snapshot per cold materialization: a read pending at close is dropped, and the reopened session's
/// own answer wins.
#[tokio::test]
async fn a_read_pending_at_close_is_dropped_and_the_reopen_asks_again() {
    let (source, mut host, _scope) = connect();
    let old = reading_memory(memory(&source));
    let first = host.next().await;
    // The session closes while the first request is pending, then opens again.
    memory(&source).forget(&SessionId::new(SESSION));
    let new = reading_memory(memory(&source));
    let second = host.next().await;
    assert_eq!(second["method"], PREFERENCES);
    assert_ne!(first["id"], second["id"]);
    let mut fresh = preferences(None);
    fresh["memoryEnabled"] = json!(true);
    host.answer(&second, fresh).await;
    assert!(new.await.unwrap().unwrap().enabled);
    // The old request answers last, with the old setting.
    let mut stale = preferences(None);
    stale["memoryEnabled"] = json!(false);
    host.answer(&first, stale).await;
    let _ = old.await.unwrap();
    assert!(
        memory(&source)
            .read(&SessionId::new(SESSION))
            .await
            .unwrap()
            .enabled,
        "the remembered answer is the reopened one"
    );
}
