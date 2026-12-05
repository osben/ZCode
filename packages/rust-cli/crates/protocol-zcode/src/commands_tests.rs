use super::*;
use rust_cli_kernel_api::permission::PermissionMode;

#[test]
fn a_guide_steers_only_into_a_running_turn() {
    let guide = Some(Requested::Guide);
    assert_eq!(
        admission(guide, Followup::Queue, Phase::Running, true, false),
        (Delivery::Steer, "guide")
    );
    assert_eq!(
        admission(None, Followup::Guide, Phase::Running, true, false),
        (Delivery::Steer, "guide")
    );
    // A session job without a turn (the goal completion verifier): a future queue item, like Node.
    assert_eq!(
        admission(guide, Followup::Queue, Phase::Running, false, false),
        (Delivery::Queue, "queue")
    );
    assert_eq!(
        admission(None, Followup::Guide, Phase::Running, false, false),
        (Delivery::Queue, "queue")
    );
}

/// Fork: an input with turn limits (an automation run) is never steered into a running turn: steered, its limits would
/// not reach the turn it joins. It queues and opens its own turn (specs/fork-rust-automations.md).
#[test]
fn an_input_with_turn_limits_or_attachments_is_not_steered() {
    let limits = InputExecution {
        state: ExecutionState::default(),
        selection: None,
        limits: TurnLimits::new(Some("auto_1"), Vec::new()),
        keeps_session_state: true,
    };
    assert!(unsteerable(false, Some(&limits)));
    assert!(unsteerable(true, None));
    let plain = InputExecution {
        limits: TurnLimits::default(),
        ..limits
    };
    assert!(!unsteerable(false, Some(&plain)));
    assert!(!unsteerable(false, None));
}

#[test]
fn attachments_queue_and_an_idle_session_starts_now() {
    assert_eq!(
        admission(
            Some(Requested::Guide),
            Followup::Guide,
            Phase::Running,
            true,
            true
        ),
        (Delivery::Queue, "queue")
    );
    assert_eq!(
        admission(None, Followup::Queue, Phase::Running, true, false),
        (Delivery::Queue, "queue")
    );
    assert_eq!(
        admission(
            Some(Requested::Guide),
            Followup::Guide,
            Phase::CompletedSuccess,
            false,
            false
        ),
        (Delivery::Queue, "startNow")
    );
}

#[test]
fn only_an_explicit_start_now_preempts_a_running_turn() {
    let envelope = |payload: serde_json::Value| -> Envelope {
        serde_json::from_value(json!({
            "commandId": "c1",
            "clientId": "desktop",
            "sessionId": "s1",
            "type": "sendText",
            "payload": payload,
        }))
        .unwrap()
    };
    assert!(requests_start_now(&envelope(
        json!({"text": "now", "requestedDelivery": "startNow"})
    )));
    assert!(!requests_start_now(&envelope(
        json!({"text": "later", "requestedDelivery": "queue"})
    )));
    assert!(!requests_start_now(&envelope(json!({"text": "plain"}))));
}

/// Fork: the incognito profile on createSession is strict, and cannot ride on a worktree reservation.
#[test]
fn an_incognito_profile_is_parsed_strictly() {
    let profile = json!({
        "projectInstructions": false, "skills": false, "hooks": false, "plugins": false, "mcp": true,
        "customAgents": false, "memory": false, "outputStyle": false, "systemPromptOverrides": false,
        "identity": false, "harness": false, "environment": false, "automationTools": false,
    });
    let parse = |payload: serde_json::Value| {
        let envelope = Envelope {
            command_id: "c1".to_owned(),
            client_id: "client".to_owned(),
            session_id: None,
            base_revision: None,
            kind: "createSession".to_owned(),
            payload: payload.clone(),
            input_origin: None,
        };
        let parsed: CreateSessionPayload = serde_json::from_value(payload).unwrap();
        incognito_of(&envelope, &parsed).map_err(|ack| ack.reason_code.clone())
    };
    assert_eq!(parse(json!({"workspaceId": "/w"})), Ok(None));
    assert_eq!(
        parse(json!({"workspaceId": "/w", "incognito": profile})),
        Ok(Some(IncognitoProfile {
            mcp: true,
            ..IncognitoProfile::LOCKDOWN
        }))
    );
    let mut versioned = profile.clone();
    versioned["version"] = json!(1);
    let invalid = Err(Some("proto.invalidPayload".to_owned()));
    assert_eq!(
        parse(json!({"workspaceId": "/w", "incognito": versioned})),
        invalid
    );
    assert_eq!(
        parse(
            json!({"workspaceId": "/w", "incognito": profile, "worktreePreparation": {"branchName": "b", "targetPath": "/t"}})
        ),
        invalid
    );
    // Node's `.optional()` refuses an explicit null; it must not create a normal session.
    assert_eq!(
        parse(json!({"workspaceId": "/w", "incognito": null})),
        invalid
    );
}

/// Fork: queries over a store whose only session `s1` is soft-deleted (Node `getSession` still returns the row).
struct DeletedRow(std::sync::Arc<rust_cli_kernel_api::testing::MemoryStore>);

#[async_trait::async_trait]
impl rust_cli_kernel_api::store::StoreQueries for DeletedRow {
    async fn import_shared_context(
        &self,
        session: &SessionId,
        import: &rust_cli_kernel_api::store::SharedContextImport,
    ) -> Result<(), rust_cli_kernel_api::store::StoreError> {
        self.0.import_shared_context(session, import).await
    }

    async fn transition_shared_context(
        &self,
        session: &SessionId,
        transition: &rust_cli_kernel_api::store::SharedContextTransition,
    ) -> Result<bool, rust_cli_kernel_api::store::StoreError> {
        self.0.transition_shared_context(session, transition).await
    }

    async fn shared_context_state(
        &self,
        session: &SessionId,
    ) -> Result<Option<Value>, rust_cli_kernel_api::store::StoreError> {
        self.0.shared_context_state(session).await
    }

    async fn metering(
        &self,
        session: &SessionId,
    ) -> Result<
        rust_cli_kernel_api::metering::SessionMetering,
        rust_cli_kernel_api::store::StoreError,
    > {
        self.0.metering(session).await
    }

    async fn request_stats(
        &self,
        session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::RequestStats, rust_cli_kernel_api::store::StoreError>
    {
        self.0.request_stats(session).await
    }

    async fn activity(
        &self,
        query: rust_cli_kernel_api::metering::ActivityQuery,
    ) -> Result<rust_cli_kernel_api::metering::ActivityStats, rust_cli_kernel_api::store::StoreError>
    {
        self.0.activity(query).await
    }

    async fn put_record(
        &self,
        session: &SessionId,
        record: &rust_cli_kernel_api::store::FrontendRecord,
    ) -> Result<(), rust_cli_kernel_api::store::StoreError> {
        self.0.put_record(session, record).await
    }

    async fn records(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<
        Vec<rust_cli_kernel_api::store::FrontendRecord>,
        rust_cli_kernel_api::store::StoreError,
    > {
        self.0.records(session, kind).await
    }

    async fn reconcile_row(
        &self,
        session: &SessionId,
    ) -> Result<Option<serde_json::Value>, rust_cli_kernel_api::store::StoreError> {
        Ok((session.as_str() == "s1")
            .then(|| json!({"directory": "/w", "title": "kept", "timeDeleted": 4000})))
    }
}

/// Fork: a kernel where `s1` reads as not found (soft-deleted) and every create is recorded.
#[derive(Default)]
struct DeletedKernel {
    creates: std::sync::Mutex<Vec<String>>,
    /// The model of each created session's selection.
    models: std::sync::Mutex<Vec<rust_cli_kernel_api::model::ModelSelection>>,
}

#[async_trait::async_trait]
impl rust_cli_kernel_api::session_api::Kernel for DeletedKernel {
    fn queries(&self) -> std::sync::Arc<dyn rust_cli_kernel_api::store::StoreQueries> {
        std::sync::Arc::new(DeletedRow(std::sync::Arc::default()))
    }

    async fn create_session(
        &self,
        request: rust_cli_kernel_api::session_api::CreateSession,
    ) -> Result<SessionId, rust_cli_kernel_api::session_api::KernelError> {
        let id = request.id.unwrap_or_else(|| SessionId::new("generated"));
        self.creates.lock().unwrap().push(id.as_str().to_owned());
        self.models.lock().unwrap().push(request.selection);
        Ok(id)
    }

    async fn open_session(
        &self,
        session: &SessionId,
    ) -> Result<
        std::sync::Arc<dyn rust_cli_kernel_api::session_api::SessionHandle>,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        Err(rust_cli_kernel_api::session_api::KernelError::NotFound {
            session: session.clone(),
        })
    }

    async fn session_snapshot(
        &self,
        session: &SessionId,
    ) -> Result<
        rust_cli_kernel_api::session_api::SessionView,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        Err(rust_cli_kernel_api::session_api::KernelError::NotFound {
            session: session.clone(),
        })
    }

    async fn list_sessions(
        &self,
        _filter: rust_cli_kernel_api::store::SessionFilter,
    ) -> Result<
        Vec<rust_cli_kernel_api::store::SessionSummary>,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        Ok(Vec::new())
    }
}

/// Fork (specs/fork-rust-agent-parity.md, "Incognito sessions"): a soft-deleted id is refused before any write, by a
/// plain create and by a reservation, like Node; before, it read as free and the kernel create upserted over the row.
#[tokio::test]
async fn a_soft_deleted_id_is_refused_before_any_write() {
    let scope = rust_cli_base::TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = rust_cli_protocol_core::connection::start(
        out,
        &scope.spawner(),
        rust_cli_protocol_core::connection::Options::default(),
    );
    let context = std::sync::Arc::new(crate::context::Context::new(
        peer,
        std::sync::Arc::new(rust_cli_kernel_api::testing::FixedClock(5)),
    ));
    let kernel = std::sync::Arc::new(DeletedKernel::default());
    let server = Server::new(
        context,
        kernel.clone(),
        scope.spawner(),
        crate::server::Defaults {
            selection: rust_cli_kernel_api::testing::selection().into(),
            mode: rust_cli_kernel_api::permission::PermissionMode::Default,
            environment: rust_cli_kernel_api::ids::EnvironmentId::new("local"),
        },
    );
    let create = |payload: serde_json::Value| Envelope {
        command_id: "c1".to_owned(),
        client_id: "client".to_owned(),
        session_id: None,
        base_revision: None,
        kind: "createSession".to_owned(),
        payload,
        input_origin: None,
    };
    let plain = create_session(
        &server,
        &create(json!({"workspaceId": "/w", "sessionId": "s1"})),
    )
    .await;
    assert_eq!(plain.status, Status::Rejected);
    assert_eq!(plain.reason_code.as_deref(), Some("proto.invalidPayload"));
    let reserved = create_session(
        &server,
        &create(json!({
            "workspaceId": "/w",
            "sessionId": "s1",
            "submissionPreparation": {"submissionId": "sub-1"},
        })),
    )
    .await;
    assert_eq!(reserved.status, Status::Rejected);
    assert_eq!(
        reserved.reason_code.as_deref(),
        Some("proto.invalidPayload")
    );
    assert!(kernel.creates.lock().unwrap().is_empty());
    // A free id still reaches the kernel create (the double cannot open the session afterwards).
    create_session(
        &server,
        &create(json!({"workspaceId": "/w", "sessionId": "s2"})),
    )
    .await;
    assert_eq!(*kernel.creates.lock().unwrap(), ["s2"]);
}

/// B1.1 (specs/fork-rust-agent-parity.md): the managed-worktree create fields are accepted and mapped onto
/// the fork's execution worktree. Node's admission order (`session-mgmt.ts`, `zcode-protocol/workspace.ts`):
/// the payload parses — a present `null` is not `undefined` (Node's zod `z.string().optional()` and the
/// generated inbound schema take a string only, so the typed parse refuses one) — then `worktreeCreation`
/// cannot ride without `cwd`, then a `cwd` on a remote workspace identity is structured refusal
/// (`guard.worktreeCwdLocalOnly`; a malformed `remote:` key is refused at resolution, like
/// `resolveWorkspaceRefFromId`). Nothing is persisted from a refused envelope.
#[tokio::test]
async fn managed_worktree_cwd_fields_parse_and_admit_like_node() {
    let scope = rust_cli_base::TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = rust_cli_protocol_core::connection::start(
        out,
        &scope.spawner(),
        rust_cli_protocol_core::connection::Options::default(),
    );
    let context = std::sync::Arc::new(crate::context::Context::new(
        peer,
        std::sync::Arc::new(rust_cli_kernel_api::testing::FixedClock(5)),
    ));
    let kernel = std::sync::Arc::new(DeletedKernel::default());
    let server = Server::new(
        context,
        kernel.clone(),
        scope.spawner(),
        crate::server::Defaults {
            selection: rust_cli_kernel_api::testing::selection().into(),
            mode: rust_cli_kernel_api::permission::PermissionMode::Default,
            environment: rust_cli_kernel_api::ids::EnvironmentId::new("local"),
        },
    );
    let create = |payload: serde_json::Value| Envelope {
        command_id: "c1".to_owned(),
        client_id: "client".to_owned(),
        session_id: None,
        base_revision: None,
        kind: "createSession".to_owned(),
        payload,
        input_origin: None,
    };
    let creation = json!({
        "path": "/w/.zcode-worktrees/one", "sha": "a1b2c3d4", "ref": null, "output": "worktree added"
    });
    // A present null is not an absent field: Node's schema refuses it, so the typed parse does too.
    for field in ["cwd", "worktreeCreation"] {
        let mut payload = json!({
            "workspaceId": "/w",
            "sessionId": "s2",
            "cwd": "/w/.zcode-worktrees/one",
            "worktreeCreation": creation,
        });
        payload[field] = Value::Null;
        let null = create_session(&server, &create(payload)).await;
        assert_eq!(null.status, Status::Rejected, "{field}: {null:?}");
        assert_eq!(null.reason_code.as_deref(), Some("proto.invalidPayload"));
    }
    // The record is Node's strict shape: a missing member or an extra key refuses the payload.
    for wrong in [
        json!({"path": "/w/.zcode-worktrees/one", "sha": "a1b2c3d4", "ref": null}),
        json!({"path": "/w/.zcode-worktrees/one", "sha": "a1b2c3d4", "ref": null,
               "output": "worktree added", "base": "main"}),
        json!({"path": "/w/.zcode-worktrees/one", "sha": "a1b2c3d4", "ref": 1, "output": "o"}),
    ] {
        let typed = create_session(
            &server,
            &create(json!({
                "workspaceId": "/w",
                "sessionId": "s2",
                "cwd": "/w/.zcode-worktrees/one",
                "worktreeCreation": wrong,
            })),
        )
        .await;
        assert_eq!(typed.status, Status::Rejected, "{wrong}: {typed:?}");
        assert_eq!(typed.reason_code.as_deref(), Some("proto.invalidPayload"));
    }
    // Node `session-mgmt.ts`: "worktreeCreation requires cwd", before `runActivation`.
    let marker = create_session(
        &server,
        &create(json!({
            "workspaceId": "/w",
            "sessionId": "s2",
            "worktreeCreation": creation,
        })),
    )
    .await;
    assert_eq!(marker.status, Status::Rejected);
    assert_eq!(marker.reason_code.as_deref(), Some("proto.invalidPayload"));
    assert_eq!(
        marker.message.as_deref(),
        Some("worktreeCreation requires cwd")
    );
    // Node `workspaceRefWithCwd`: a remote workspace identity is structured refusal, not a remote resolve.
    let remote = create_session(
        &server,
        &create(json!({
            "workspaceId": "remote:ssh:h:22:u:/w",
            "sessionId": "s2",
            "cwd": "/w/.zcode-worktrees/one",
        })),
    )
    .await;
    assert_eq!(remote.status, Status::Failed, "{remote:?}");
    assert_eq!(
        remote.reason_code.as_deref(),
        Some("guard.worktreeCwdLocalOnly")
    );
    assert_eq!(
        remote.message.as_deref(),
        Some("session cwd override only supports local workspaces: remote:ssh:h:22:u:/w")
    );
    // A malformed `remote:` key is refused at resolution, fail-closed like `resolveWorkspaceRefFromId`.
    let malformed = create_session(
        &server,
        &create(json!({
            "workspaceId": "remote:not-an-identity",
            "sessionId": "s2",
            "cwd": "/w/.zcode-worktrees/one",
        })),
    )
    .await;
    assert_eq!(malformed.status, Status::Failed, "{malformed:?}");
    assert_eq!(
        malformed.reason_code.as_deref(),
        Some("fault.command.executionFailed")
    );
    assert_eq!(
        malformed.message.as_deref(),
        Some("Invalid remote workspace identity: remote:not-an-identity")
    );
    assert!(kernel.creates.lock().unwrap().is_empty());
    // Without the fields the create is unchanged: it reaches the kernel.
    create_session(
        &server,
        &create(json!({"workspaceId": "/w", "sessionId": "s2"})),
    )
    .await;
    assert_eq!(*kernel.creates.lock().unwrap(), ["s2"]);
}

/// B9 (fork spec `fork-rust-credential-cipher.md` F3): the default is read at each session creation, so a degraded
/// default revised later reaches only the sessions created after the revision.
#[tokio::test]
async fn a_revised_default_reaches_only_new_sessions() {
    let scope = rust_cli_base::TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = rust_cli_protocol_core::connection::start(
        out,
        &scope.spawner(),
        rust_cli_protocol_core::connection::Options::default(),
    );
    let context = std::sync::Arc::new(crate::context::Context::new(
        peer,
        std::sync::Arc::new(rust_cli_kernel_api::testing::FixedClock(5)),
    ));
    let (settle, default) = rust_cli_kernel_api::default_model::DefaultModel::pending();
    settle.settle(rust_cli_kernel_api::model::ModelSelection::new(
        "personal:gateway",
        "degraded",
    ));
    let kernel = std::sync::Arc::new(DeletedKernel::default());
    let server = Server::new(
        context,
        kernel.clone(),
        scope.spawner(),
        crate::server::Defaults {
            selection: default,
            mode: rust_cli_kernel_api::permission::PermissionMode::Default,
            environment: rust_cli_kernel_api::ids::EnvironmentId::new("local"),
        },
    );
    let create = |id: &str| Envelope {
        command_id: format!("c-{id}"),
        client_id: "client".to_owned(),
        session_id: None,
        base_revision: None,
        kind: "createSession".to_owned(),
        payload: json!({"workspaceId": "/w", "sessionId": id}),
        input_origin: None,
    };
    create_session(&server, &create("s2")).await;
    settle.settle(rust_cli_kernel_api::model::ModelSelection::new(
        "account:zai-individual-coding-plan",
        "full",
    ));
    create_session(&server, &create("s3")).await;
    let created: Vec<(String, String)> = kernel
        .models
        .lock()
        .unwrap()
        .iter()
        .map(|s| (s.provider.clone(), s.model.clone()))
        .collect();
    assert_eq!(
        created,
        [
            ("personal:gateway".to_owned(), "degraded".to_owned()),
            (
                "account:zai-individual-coding-plan".to_owned(),
                "full".to_owned()
            ),
        ]
    );
}

/// Fork: each field of an input's execution state overrides the session's own (Node `resolveExecutionState`): a plan
/// switch without a mode turns plan on in the session's mode, so a plan-mode first input never runs with defaults.
#[test]
fn a_plan_switch_without_a_mode_keeps_the_session_mode() {
    let input: Input =
        serde_json::from_value(serde_json::json!({"text": "x", "planEnabled": true})).unwrap();
    let mut view = rust_cli_kernel_api::session_api::SessionView::new(
        rust_cli_kernel_api::store::SessionMeta {
            id: SessionId::new("s1"),
            kind: rust_cli_kernel_api::store::SessionKind::Interactive,
            parent: None,
            workspace: rust_cli_kernel_api::env::WorkspaceRef {
                environment: rust_cli_kernel_api::ids::EnvironmentId::new("local"),
                root: rust_cli_kernel_api::env::EnvPath::new("/w"),
            },
            title: String::new(),
            trace: rust_cli_kernel_api::ids::TraceId::new("trace"),
            created_at_ms: 1000,
            incognito: None,
        },
        Vec::new(),
        rust_cli_kernel_api::testing::selection(),
        PermissionMode::AcceptEdits,
    );
    view.plan = false;
    let execution = input_execution(&input, Some(&view)).unwrap();
    assert_eq!(execution.state.mode, PermissionMode::AcceptEdits);
    assert!(execution.state.plan);
    let plain: Input = serde_json::from_value(serde_json::json!({"text": "x"})).unwrap();
    assert!(input_execution(&plain, Some(&view)).is_none());
}

/// Fork (specs/fork-rust-automations.md, slice 1 item 4): `automationId` and `toolDisallowlist` ride on the input's
/// execution, so they apply to that turn only, queued or not; the session's state is unchanged.
#[test]
fn an_automation_input_carries_its_turn_limits() {
    let input: Input = serde_json::from_value(serde_json::json!({
        "text": "run", "automationId": " auto_1 ",
        "toolDisallowlist": ["CronCreate", "CronUpdate", "CronDelete"],
    }))
    .unwrap();
    let execution = input_execution(&input, None).expect("limits alone make an execution");
    assert!(
        execution.keeps_session_state,
        "no mode or plan named: the session's state is left alone (Node gives no state)"
    );
    assert_eq!(execution.selection, None);
    assert_eq!(execution.limits.automation(), Some("auto_1"));
    assert!(execution.limits.hides("CronCreate"));
    assert!(!execution.limits.hides("CronPauseSelf"));
    let blank: Input =
        serde_json::from_value(serde_json::json!({"text": "x", "automationId": "  "})).unwrap();
    assert!(
        input_execution(&blank, None).is_none(),
        "a blank id is no automation"
    );
    // A mode named with the limits is frozen like any other input's.
    let moded: Input = serde_json::from_value(
        serde_json::json!({"text": "run", "automationId": "auto_1", "mode": "auto"}),
    )
    .unwrap();
    assert!(!input_execution(&moded, None).unwrap().keeps_session_state);
}

/// Fork (specs/fork-rust-automations.md, slice 3): `offPeakTaskId` hides OffPeakCreate on the turn its input opens, so
/// an off-peak run cannot queue more off-peak work (Node `OFF_PEAK_EXECUTION_TOOL_DENYLIST`). OffPeakList stays.
#[test]
fn an_off_peak_input_hides_offpeak_create_on_its_turn() {
    let input: Input = serde_json::from_value(serde_json::json!({
        "text": "run", "offPeakTaskId": "oft_1", "offPeakRunType": "init",
    }))
    .unwrap();
    let execution = input_execution(&input, None).expect("an off-peak input carries its limits");
    assert!(execution.limits.hides("OffPeakCreate"));
    assert!(!execution.limits.hides("OffPeakList"));
    let ordinary: Input =
        serde_json::from_value(serde_json::json!({"text": "x", "mode": "auto"})).unwrap();
    assert!(
        !input_execution(&ordinary, None)
            .unwrap()
            .limits
            .hides("OffPeakCreate")
    );
}

/// Fork: Node `resolveExecutionState(input, current)` (`packages/shared/src/execution-state.ts`) case by case.
#[test]
fn execution_state_resolves_like_node() {
    use rust_cli_kernel_api::permission::ExecutionState;
    let state = |mode, plan| ExecutionState { mode, plan };
    let current = state(PermissionMode::AcceptEdits, true);
    let cases: [(Option<&str>, Option<bool>, Option<ExecutionState>); 8] = [
        (None, None, None),
        (Some("unknown"), None, None),
        // The legacy plan is no mode: the current mode stays, plan turns on unless planEnabled says otherwise.
        (
            Some("plan"),
            None,
            Some(state(PermissionMode::AcceptEdits, true)),
        ),
        (
            Some("plan"),
            Some(false),
            Some(state(PermissionMode::AcceptEdits, false)),
        ),
        // A known mode turns plan off unless planEnabled says otherwise.
        (
            Some("build"),
            None,
            Some(state(PermissionMode::Default, false)),
        ),
        (
            Some("yolo"),
            Some(true),
            Some(state(PermissionMode::BypassPermissions, true)),
        ),
        (
            None,
            Some(false),
            Some(state(PermissionMode::AcceptEdits, false)),
        ),
        (
            Some("unknown"),
            Some(false),
            Some(state(PermissionMode::AcceptEdits, false)),
        ),
    ];
    for (mode, plan, expected) in cases {
        assert_eq!(
            resolve_execution(mode, plan, current),
            expected,
            "{mode:?} {plan:?}"
        );
    }
    // Node's default current (build, plan off): `{mode: "plan"}` alone is build with plan on.
    assert_eq!(
        resolve_execution(Some("plan"), None, ExecutionState::default()),
        Some(state(PermissionMode::Default, true))
    );
}

/// Fork: Node `inputIntentMetadata`: the admitted facts in Node's key order; the quotes as sent (absent stays absent,
/// `[]` stays `[]`); `text` is the typed text, without the quote block (the session composes it after slash
/// expansion and the prompt hook).
#[test]
fn an_app_input_is_admitted_with_nodes_intent() {
    let envelope = |client: &str, origin: Option<&str>| -> Envelope {
        let mut value = json!({
            "commandId": "c1",
            "clientId": client,
            "sessionId": "s1",
            "type": "sendText",
            "payload": {},
        });
        if let Some(origin) = origin {
            value["inputOrigin"] = json!(origin);
        }
        serde_json::from_value(value).unwrap()
    };
    let input: Input = serde_json::from_value(json!({
        "text": "explain this",
        "mode": "default",
        "planEnabled": false,
        "conversationQuotes": [{"text": "E2E selection"}],
        "botGroupSource": {"botId": "b1", "provider": "feishu", "chatId": "oc_1", "senderId": "ou_1",
            "senderName": "Ann", "messageId": "om_1", "threadId": "omt_1", "authorizationId": "a1"},
        "attachments": [{"kind": "file", "reference": "r1"}],
    }))
    .unwrap();
    let intent = input_intent(
        &envelope("desktop-client", Some("desktop")),
        &input,
        QueuedKind::Text,
        input.conversation_quotes.as_deref(),
        ("queue", "queue"),
        (3, 1500),
    );
    assert_eq!(
        serde_json::to_string(&intent).unwrap(),
        serde_json::to_string(&json!({
            "inputOrigin": "desktop",
            "conversationQuotes": [{"text": "E2E selection"}],
            // Fork: the bot source as sent, right after the quotes (Node `inputIntentMetadata`).
            "botGroupSource": {"botId": "b1", "provider": "feishu", "chatId": "oc_1", "senderId": "ou_1",
            "senderName": "Ann", "messageId": "om_1", "threadId": "omt_1", "authorizationId": "a1"},
            "sourceCommandId": "c1",
            "queueItemId": "queue_c1",
            "clientId": "desktop-client",
            "kind": "sendText",
            "text": "explain this",
            "mode": "default",
            "planEnabled": false,
            "admissionSeq": 3,
            "admittedAt": 1500,
            "requestedDelivery": "queue",
            "admittedDelivery": "queue",
            "attachmentRefs": [{"kind": "file", "reference": "r1"}],
        }))
        .unwrap()
    );

    let empty: Input =
        serde_json::from_value(json!({"text": "objective", "conversationQuotes": []})).unwrap();
    let goal = input_intent(
        &envelope("", Some("web")),
        &empty,
        QueuedKind::Goal,
        empty.conversation_quotes.as_deref(),
        ("startNow", "startNow"),
        (1, 1),
    );
    assert_eq!(goal.quotes(), Some(Vec::new()));
    assert_eq!(goal.str("kind"), Some("sendGoalCommand"));
    assert_eq!(goal.str("clientId"), Some("cli"));
    assert_eq!(goal.text(), Some("objective"));
    assert!(goal.get("inputOrigin").is_none());

    let plain: Input = serde_json::from_value(json!({"text": "hi"})).unwrap();
    assert_eq!(plain.conversation_quotes, None);
}

/// B4 (specs/fork-rust-agent-parity.md): `sendText` and `createSession.firstInput` carry an extension source onto the
/// intent as Node's last key; an input without a source has no key.
/// B4: the stored source uses the schema's key order whatever order the Host sent (zod rebuilds the object).
#[test]
fn a_source_is_stored_in_the_schema_key_order() {
    let envelope: Envelope = serde_json::from_value(json!({
        "commandId": "c2",
        "clientId": "plugin-host",
        "sessionId": "s1",
        "type": "sendText",
        "payload": {},
    }))
    .unwrap();
    let reversed = json!({"pluginId": "p", "kind": "extension"});
    let input: Input = serde_json::from_value(json!({"text": "hi", "source": reversed})).unwrap();
    let intent = input_intent(
        &envelope,
        &input,
        QueuedKind::Text,
        None,
        ("startNow", "startNow"),
        (1, 1),
    );
    assert_eq!(
        serde_json::to_string(intent.get("source").unwrap()).unwrap(),
        r#"{"kind":"extension","pluginId":"p"}"#
    );
    let session = json!({"title": "t", "sessionId": "s", "kind": "session"});
    let input: Input = serde_json::from_value(json!({"text": "hi", "source": session})).unwrap();
    let intent = input_intent(
        &envelope,
        &input,
        QueuedKind::Text,
        None,
        ("startNow", "startNow"),
        (1, 1),
    );
    assert_eq!(
        serde_json::to_string(intent.get("source").unwrap()).unwrap(),
        r#"{"kind":"session","sessionId":"s","title":"t"}"#
    );
}

#[test]
fn an_extension_source_is_copied_onto_the_intent() {
    let source = json!({"kind": "extension", "pluginId": "gitlab@zcode-plugins-example"});
    let envelope: Envelope = serde_json::from_value(json!({
        "commandId": "c1",
        "clientId": "plugin-host",
        "sessionId": "s1",
        "type": "sendText",
        "payload": {},
    }))
    .unwrap();
    let input: Input = serde_json::from_value(json!({"text": "hi", "source": source})).unwrap();
    let intent = input_intent(
        &envelope,
        &input,
        QueuedKind::Text,
        None,
        ("queue", "queue"),
        (3, 1500),
    );
    assert_eq!(
        serde_json::to_string(&intent).unwrap(),
        serde_json::to_string(&json!({
            "sourceCommandId": "c1",
            "queueItemId": "queue_c1",
            "clientId": "plugin-host",
            "kind": "sendText",
            "text": "hi",
            "admissionSeq": 3,
            "admittedAt": 1500,
            "requestedDelivery": "queue",
            "admittedDelivery": "queue",
            "source": source,
        }))
        .unwrap()
    );

    let create: CreateSessionPayload = serde_json::from_value(json!({
        "workspaceId": "/w",
        "firstInput": {"text": "hi", "source": source},
    }))
    .unwrap();
    assert_eq!(
        create.first_input.and_then(|first| first.source),
        Some(source)
    );

    let plain: Input = serde_json::from_value(json!({"text": "hi"})).unwrap();
    let intent = input_intent(
        &envelope,
        &plain,
        QueuedKind::Text,
        None,
        ("queue", "queue"),
        (3, 1500),
    );
    assert!(intent.get("source").is_none());
}

/// B4 (specs/fork-rust-agent-parity.md): `sendGoalCommand` drops the source, valid or not, because Node's goal schema
/// has no `source` (zod strips it). A goal's intent and card carry no extension origin; `sendText` keeps it.
#[test]
fn a_goal_command_never_carries_a_source() {
    let valid = json!({"kind": "extension", "pluginId": "gitlab@zcode-plugins-example"});
    let invalid = json!({"kind": "extension"});
    let envelope: Envelope = serde_json::from_value(json!({
        "commandId": "g1",
        "clientId": "plugin-host",
        "sessionId": "s1",
        "type": "sendGoalCommand",
        "payload": {},
    }))
    .unwrap();
    for source in [valid.clone(), invalid] {
        let input: Input =
            serde_json::from_value(json!({"text": "objective", "source": source})).unwrap();
        let goal = without_goal_source(QueuedKind::Goal, input);
        let intent = input_intent(
            &envelope,
            &goal,
            QueuedKind::Goal,
            None,
            ("startNow", "startNow"),
            (1, 1),
        );
        assert_eq!(intent.str("kind"), Some("sendGoalCommand"));
        assert!(intent.get("source").is_none(), "{intent:?}");
        assert!(intent.fields().get("source").is_none());
    }
    let text: Input = serde_json::from_value(json!({"text": "hi", "source": valid})).unwrap();
    let text = without_goal_source(QueuedKind::Text, text);
    let intent = input_intent(
        &envelope,
        &text,
        QueuedKind::Text,
        None,
        ("startNow", "startNow"),
        (1, 1),
    );
    assert_eq!(intent.get("source"), Some(&valid));
}

/// Node `session-flow.ts` answers a `sendText` from Core's admission in both directions: a started input is
/// `startNow`, a queued one `queue`. The projection's prediction loses in both races: a turn that ended between the
/// snapshot and the submit (predicted `queue` or `guide`, the kernel started it) and a lease or turn that appeared
/// (predicted `startNow`, the kernel queued it). A queued guide stays `guide` (it steers into the running turn).
#[test]
fn the_ack_follows_the_kernels_admission_both_ways() {
    use rust_cli_kernel_api::session_api::{Ack as KernelAck, CommandResult};
    let started = KernelAck::Accepted {
        result: CommandResult::Done,
    };
    let queued = KernelAck::Accepted {
        result: CommandResult::Queued,
    };
    assert_eq!(acked_delivery("queue", &started), "startNow");
    assert_eq!(acked_delivery("guide", &started), "startNow");
    assert_eq!(acked_delivery("startNow", &started), "startNow");
    assert_eq!(acked_delivery("startNow", &queued), "queue");
    assert_eq!(acked_delivery("queue", &queued), "queue");
    assert_eq!(acked_delivery("guide", &queued), "guide");
}

/// A session stub that answers every command with one kernel ACK and records the commands it got.
struct GrantHandle {
    id: rust_cli_kernel_api::ids::SessionId,
    ack: rust_cli_kernel_api::session_api::Ack,
    sent: std::sync::Mutex<Vec<rust_cli_kernel_api::session_api::Command>>,
    /// The asks pending in this session (its view).
    pending: Vec<&'static str>,
}

#[async_trait::async_trait]
impl rust_cli_kernel_api::testing::HandleOverride for GrantHandle {
    fn id(&self) -> &rust_cli_kernel_api::ids::SessionId {
        &self.id
    }

    async fn send(
        &self,
        command: rust_cli_kernel_api::session_api::CommandEnvelope,
    ) -> rust_cli_kernel_api::session_api::Ack {
        self.sent.lock().unwrap().push(command.command);
        self.ack.clone()
    }

    fn subscribe(
        &self,
        _after: Option<u64>,
    ) -> futures_util::stream::BoxStream<'static, rust_cli_kernel_api::session_api::SequencedEvent>
    {
        Box::pin(futures_util::stream::empty())
    }

    async fn view(
        &self,
    ) -> Result<
        rust_cli_kernel_api::session_api::SessionView,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        use rust_cli_kernel_api::ids::{InteractionId, ToolUseId};
        let meta = rust_cli_kernel_api::store::SessionMeta {
            id: self.id.clone(),
            kind: rust_cli_kernel_api::store::SessionKind::Interactive,
            parent: None,
            workspace: rust_cli_kernel_api::env::WorkspaceRef {
                environment: rust_cli_kernel_api::ids::EnvironmentId::new("local"),
                root: rust_cli_kernel_api::env::EnvPath::new("/w"),
            },
            title: String::new(),
            trace: rust_cli_kernel_api::ids::TraceId::new("trace"),
            created_at_ms: 0,
            incognito: None,
        };
        let mut view = rust_cli_kernel_api::session_api::SessionView::new(
            meta,
            Vec::new(),
            rust_cli_kernel_api::testing::selection(),
            PermissionMode::Default,
        );
        view.pending = self
            .pending
            .iter()
            .map(|id| {
                let request = rust_cli_kernel_api::orchestration::InteractionRequest::Permission {
                    interaction: None,
                    origin: None,
                    tool_use: ToolUseId::new("toolu_1"),
                    tool: "Bash".into(),
                    input: json!({}),
                    message: "ask".into(),
                    suggestions: Vec::new(),
                    rule_seed: None,
                    asked_by: None,
                    machine: Default::default(),
                    once: false,
                    independent: false,
                    session_allow: false,
                    display: None,
                };
                (InteractionId::new(*id), request)
            })
            .collect();
        Ok(view)
    }
}

/// B3 (Node `resolvePermissionMode` through the gateway): the mode switch options send one
/// `GrantPermissionMode`; a real grant answers `resolvedBy` (the App's recent permission preference reads it); an ask
/// pending nowhere is a late answer, accepted without a result (Node's idempotent miss); an ask pending in another
/// session fails like Node's registry; a refusal is `failed` with `fault.command.executionFailed` and the broker's
/// reason.
#[tokio::test]
async fn a_mode_switch_answer_grants_through_one_command() {
    use rust_cli_kernel_api::session_api::{
        Ack as KernelAck, Command as KernelCommand, CommandResult,
    };
    let envelope: Envelope = serde_json::from_value(json!({
        "commandId": "cmd_1", "clientId": "client_a", "sessionId": "s1", "type": "resolveInteraction",
        "payload": {"interactionId": "int_1", "answer": {"optionId": "allowAndSwitchGuarded"}},
    }))
    .unwrap();
    assert_eq!(
        grant_mode("allowAndSwitchGuarded"),
        Some(PermissionMode::Guarded)
    );
    assert_eq!(
        grant_mode("fullAccess"),
        Some(PermissionMode::BypassPermissions)
    );
    assert_eq!(grant_mode("allowOnce"), None);
    let stub = |id: &str, ack: KernelAck, pending: Vec<&'static str>| GrantHandle {
        id: rust_cli_kernel_api::ids::SessionId::new(id),
        ack,
        sent: Default::default(),
        pending,
    };
    let run_with = |ack: KernelAck, elsewhere: Vec<&'static str>| {
        let envelope = envelope.clone();
        async move {
            let handle = stub("s1", ack.clone(), Vec::new());
            let other: std::sync::Arc<dyn SessionHandle> =
                std::sync::Arc::new(stub("s2", ack, elsewhere));
            let others = move || vec![other];
            let reply = grant(
                &handle,
                others,
                &envelope,
                7,
                "int_1",
                PermissionMode::Guarded,
            )
            .await;
            let sent = handle.sent.into_inner().unwrap();
            assert!(
                matches!(
                    sent.as_slice(),
                    [KernelCommand::GrantPermissionMode { interaction, mode: PermissionMode::Guarded }]
                        if interaction == "int_1"
                ),
                "{sent:?}"
            );
            reply
        }
    };
    let run = |ack: KernelAck| run_with(ack, Vec::new());
    let granted = run(KernelAck::Accepted {
        result: CommandResult::Done,
    })
    .await;
    assert_eq!(granted.status, Status::Accepted);
    assert_eq!(
        granted.result,
        Some(json!({"type": "resolveInteraction",
            "resolvedBy": {"clientId": "client_a", "optionId": "allowAndSwitchGuarded"}}))
    );
    let late = run(KernelAck::Accepted {
        result: CommandResult::NotPending,
    })
    .await;
    assert_eq!(
        (late.status, late.reason_code.as_deref(), late.result),
        (Status::Accepted, None, None)
    );
    let foreign = run_with(
        KernelAck::Accepted {
            result: CommandResult::NotPending,
        },
        vec!["int_1"],
    )
    .await;
    assert_eq!(
        (
            foreign.status,
            foreign.reason_code.as_deref(),
            foreign.message.as_deref()
        ),
        (
            Status::Failed,
            Some("fault.command.executionFailed"),
            Some("Full access is not supported for this interaction")
        )
    );
    let refused = run(KernelAck::Rejected {
        reason: "Already in autonomous mode".to_owned(),
    })
    .await;
    assert_eq!(
        (
            refused.status,
            refused.reason_code.as_deref(),
            refused.message.as_deref()
        ),
        (
            Status::Failed,
            Some("fault.command.executionFailed"),
            Some("Already in autonomous mode")
        )
    );
    assert_eq!(run(KernelAck::Duplicate).await.status, Status::Duplicate);
}

/// #422 review P2-1: `allowAlways` on an ask that offers no always-allow option (a `once` or
/// an independent ask) denies, like Node's broker for an option it did not offer; on a normal ask it remembers the
/// suggestions.
#[test]
fn allow_always_denies_an_ask_that_does_not_offer_it() {
    use rust_cli_kernel_api::interaction::PermissionAnswer;
    use rust_cli_kernel_api::permission::PermissionRule;
    let rule = PermissionRule {
        tool: "Bash".to_owned(),
        content: Some("ls:*".to_owned()),
    };
    let offered = |always: bool| Offered {
        suggestions: vec![rule.clone()],
        always,
        session: false,
        workflow: false,
    };
    assert_eq!(
        permission_answer(Some("allowAlways"), offered(true), None, None),
        PermissionAnswer::Allow {
            remember: vec![rule.clone()]
        }
    );
    assert_eq!(
        permission_answer(Some("allowAlways"), offered(false), Some(" no "), None),
        PermissionAnswer::Deny {
            feedback: Some("no".to_owned())
        }
    );
    assert_eq!(
        permission_answer(Some("allowOnce"), offered(false), None, None),
        PermissionAnswer::Allow {
            remember: Vec::new()
        }
    );
}

/// Fork (F3b(c)): an MCP elicitation is not a permission ask, so `resolve` sends its `resolveInteraction` answer to
/// `resolve_elicitation` (the `Offered::of` fall-through), which maps it to `Answer::McpElicitation`.
#[test]
fn an_mcp_elicitation_answer_is_not_a_permission_answer() {
    use rust_cli_kernel_api::ids::ToolUseId;
    use rust_cli_kernel_api::orchestration::InteractionRequest;
    let request = InteractionRequest::McpElicitation {
        tool_use: ToolUseId::new("toolu_1"),
        server: "files".to_owned(),
        message: "Name?".to_owned(),
        requested_schema: json!({"type": "object", "properties": {"name": {"type": "string"}}}),
        origin: None,
    };
    assert!(Offered::of(&request).is_none());
}

/// #422 review P2-1: only an ask that is neither `once` nor independent offers always-allow.
#[test]
fn only_a_normal_ask_offers_always_allow() {
    use rust_cli_kernel_api::ids::ToolUseId;
    use rust_cli_kernel_api::orchestration::InteractionRequest;
    let ask = |once: bool, independent: bool| InteractionRequest::Permission {
        interaction: None,
        origin: None,
        tool_use: ToolUseId::new("toolu_1"),
        tool: "Bash".into(),
        input: json!({}),
        message: "ask".into(),
        suggestions: Vec::new(),
        rule_seed: None,
        asked_by: None,
        machine: Default::default(),
        once,
        independent,
        session_allow: false,
        display: None,
    };
    let always = |request: InteractionRequest| {
        let (offered, tool) = Offered::of(&request).unwrap();
        assert_eq!(tool.as_str(), "toolu_1");
        offered.always
    };
    assert!(always(ask(false, false)));
    assert!(!always(ask(true, false)));
    assert!(!always(ask(false, true)));
}

/// An ask without suggestions (an MCP tool) remembers Node's default rule on `allowAlways`
/// (`permission-options.ts` `defaultPermissionUpdates`); before this nothing was remembered and the next call asked
/// again. Suggestions, when there are any, win.
#[test]
fn allow_always_without_suggestions_remembers_nodes_default_rule() {
    use rust_cli_kernel_api::ids::ToolUseId;
    use rust_cli_kernel_api::interaction::PermissionAnswer;
    use rust_cli_kernel_api::orchestration::InteractionRequest;
    use rust_cli_kernel_api::permission::PermissionRule;
    const TOOL: &str = "mcp__plugin_e2e-mcp-mention_mention__mention_search";
    let ask = |input: serde_json::Value, suggestions: Vec<PermissionRule>| {
        InteractionRequest::Permission {
            interaction: None,
            origin: None,
            tool_use: ToolUseId::new("toolu_1"),
            tool: TOOL.into(),
            input,
            message: "ask".into(),
            suggestions,
            rule_seed: None,
            asked_by: None,
            machine: Default::default(),
            once: false,
            independent: false,
            session_allow: false,
            display: None,
        }
    };
    let remembered = |request: InteractionRequest| {
        let (offered, _) = Offered::of(&request).unwrap();
        match permission_answer(Some("allowAlways"), offered, None, None) {
            PermissionAnswer::Allow { remember } => remember,
            other => panic!("{other:?}"),
        }
    };
    let rule = |content: Option<&str>| PermissionRule {
        tool: TOOL.to_owned(),
        content: content.map(str::to_owned),
    };
    assert_eq!(
        remembered(ask(json!({"query": "a"}), Vec::new())),
        [rule(None)]
    );
    assert_eq!(
        remembered(ask(
            json!({"query": "a", "path": "/docs", "url": " "}),
            Vec::new()
        )),
        [rule(Some("/docs"))]
    );
    assert_eq!(
        remembered(ask(json!({"path": "  ", "pattern": "*.md"}), Vec::new())),
        [rule(Some("*.md"))]
    );
    assert_eq!(
        remembered(ask(json!("hello"), Vec::new())),
        [rule(Some("hello"))]
    );
    assert_eq!(remembered(ask(json!("  "), Vec::new())), [rule(None)]);
    let suggested = PermissionRule {
        tool: "Bash".to_owned(),
        content: Some("ls:*".to_owned()),
    };
    assert_eq!(
        remembered(ask(json!({"path": "/docs"}), vec![suggested.clone()])),
        [suggested]
    );
}

#[test]
fn the_remembered_input_keeps_the_host_automation_for_the_telemetry_facts() {
    let envelope: Envelope = serde_json::from_value(json!({
        "commandId": "auto_1:manual:7f1c",
        "clientId": "host",
        "sessionId": "s1",
        "type": "sendText",
        "payload": {},
    }))
    .unwrap();
    let meta = |payload: serde_json::Value| {
        let input: Input = serde_json::from_value(payload).unwrap();
        input_meta(&envelope, &input, "startNow", "startNow").automation
    };
    assert_eq!(
        meta(json!({"text": "run", "automationId": " auto_1 "})).as_deref(),
        Some("auto_1")
    );
    assert_eq!(meta(json!({"text": "run", "automationId": "  "})), None);
    assert_eq!(meta(json!({"text": "run"})), None);
}

/// Fork (F3b a): an ask that offers the session allow swaps the project option for "Always allow in this session"
/// (optionId `allowSession`, Node's wire). The answer is accepted only when offered, and never as a project rule.
#[test]
fn a_session_ask_offers_the_session_allow_in_place_of_the_project_option() {
    use rust_cli_kernel_api::ids::ToolUseId;
    use rust_cli_kernel_api::orchestration::{InteractionRequest, PermissionAnswer};
    let ask = |session_allow: bool| InteractionRequest::Permission {
        interaction: None,
        origin: None,
        tool_use: ToolUseId::new("toolu_1"),
        tool: "app__search".into(),
        input: json!({}),
        message: "ask".into(),
        suggestions: Vec::new(),
        rule_seed: None,
        asked_by: None,
        machine: Default::default(),
        once: false,
        independent: false,
        session_allow,
        display: None,
    };
    let offered = |request: &InteractionRequest| Offered::of(request).unwrap().0;
    let session = ask(true);
    assert!(!offered(&session).always);
    assert!(offered(&session).session);
    assert!(matches!(
        permission_answer(Some("allowSession"), offered(&session), None, None),
        PermissionAnswer::AllowSession
    ));
    assert!(matches!(
        permission_answer(Some("allowAlways"), offered(&session), None, None),
        PermissionAnswer::Deny { .. }
    ));
    let plain = ask(false);
    assert!(!offered(&plain).session);
    assert!(matches!(
        permission_answer(Some("allowSession"), offered(&plain), None, None),
        PermissionAnswer::Deny { .. }
    ));
}

/// Fork (off-peak admission follow-ups): a kernel whose session `s1` answers every command with one ACK (`handle`), and
/// which records the sessions it creates.
struct OffPeakKernel {
    handle: std::sync::Arc<GrantHandle>,
    creates: std::sync::Mutex<Vec<String>>,
    /// The store behind `queries()`, shared by every call (the shared context tests read its entry back).
    store: std::sync::Arc<rust_cli_kernel_api::testing::MemoryStore>,
}

#[async_trait::async_trait]
impl rust_cli_kernel_api::session_api::Kernel for OffPeakKernel {
    fn queries(&self) -> std::sync::Arc<dyn rust_cli_kernel_api::store::StoreQueries> {
        std::sync::Arc::new(DeletedRow(self.store.clone()))
    }

    async fn create_session(
        &self,
        request: rust_cli_kernel_api::session_api::CreateSession,
    ) -> Result<rust_cli_kernel_api::ids::SessionId, rust_cli_kernel_api::session_api::KernelError>
    {
        let id = request
            .id
            .unwrap_or_else(|| rust_cli_kernel_api::ids::SessionId::new("generated"));
        self.creates.lock().unwrap().push(id.as_str().to_owned());
        Ok(id)
    }

    async fn open_session(
        &self,
        session: &rust_cli_kernel_api::ids::SessionId,
    ) -> Result<
        std::sync::Arc<dyn rust_cli_kernel_api::session_api::SessionHandle>,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        if session.as_str() != "s1" {
            return Err(rust_cli_kernel_api::session_api::KernelError::NotFound {
                session: session.clone(),
            });
        }
        let handle: std::sync::Arc<dyn rust_cli_kernel_api::session_api::SessionHandle> =
            self.handle.clone();
        Ok(handle)
    }

    async fn session_snapshot(
        &self,
        session: &rust_cli_kernel_api::ids::SessionId,
    ) -> Result<
        rust_cli_kernel_api::session_api::SessionView,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        Err(rust_cli_kernel_api::session_api::KernelError::NotFound {
            session: session.clone(),
        })
    }

    async fn list_sessions(
        &self,
        _filter: rust_cli_kernel_api::store::SessionFilter,
    ) -> Result<
        Vec<rust_cli_kernel_api::store::SessionSummary>,
        rust_cli_kernel_api::session_api::KernelError,
    > {
        Ok(Vec::new())
    }
}

/// A server over [`OffPeakKernel`] whose session `s1` answers its submits with `ack`.
fn off_peak_server(
    ack: rust_cli_kernel_api::session_api::Ack,
) -> (
    rust_cli_base::TaskScope,
    Server,
    std::sync::Arc<OffPeakKernel>,
) {
    let scope = rust_cli_base::TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = rust_cli_protocol_core::connection::start(
        out,
        &scope.spawner(),
        rust_cli_protocol_core::connection::Options::default(),
    );
    let context = std::sync::Arc::new(crate::context::Context::new(
        peer,
        std::sync::Arc::new(rust_cli_kernel_api::testing::FixedClock(5)),
    ));
    let kernel = std::sync::Arc::new(OffPeakKernel {
        handle: std::sync::Arc::new(GrantHandle {
            id: rust_cli_kernel_api::ids::SessionId::new("s1"),
            ack,
            sent: Default::default(),
            pending: Vec::new(),
        }),
        creates: Default::default(),
        store: Default::default(),
    });
    let server = Server::new(
        context,
        kernel.clone(),
        scope.spawner(),
        crate::server::Defaults {
            selection: rust_cli_kernel_api::testing::selection().into(),
            mode: rust_cli_kernel_api::permission::PermissionMode::Default,
            environment: rust_cli_kernel_api::ids::EnvironmentId::new("local"),
        },
    );
    (scope, server, kernel)
}

fn command_envelope(id: &str, kind: &str, session: Option<&str>, payload: Value) -> Envelope {
    serde_json::from_value(json!({
        "commandId": id, "clientId": "client", "sessionId": session, "type": kind, "payload": payload,
    }))
    .unwrap()
}

/// A `sendText` input carrying `modelExecution.offPeak` with the given execution id.
fn off_peak_text(execution: &str) -> Value {
    json!({
        "text": "run", "offPeakTaskId": "oft_1",
        "modelSelection": {"providerId": "zai", "modelId": "glm-idle"},
        "modelExecution": {"offPeak": {"executionId": execution, "ticketId": "tkt_1", "providerErrorCode": "3105"}},
    })
}

/// Node `resolveTurnOffPeakTaskId`: without an explicit `offPeakTaskId` an input id of the form
/// `offpeak-<id>[:resume:<id>]` names the task, so a resumed dispatch still hides OffPeakCreate on its turn.
#[test]
fn the_off_peak_task_id_falls_back_to_the_input_id_prefix() {
    let resolve = resolve_off_peak_task_id;
    assert_eq!(resolve(Some(" oft_1 "), "x").as_deref(), Some("oft_1"));
    assert_eq!(
        resolve(None, "offpeak-abc:resume:def").as_deref(),
        Some("offpeak-abc")
    );
    assert_eq!(
        resolve(None, " offpeak-abc ").as_deref(),
        Some("offpeak-abc")
    );
    assert_eq!(
        resolve(Some("  "), "offpeak-abc").as_deref(),
        Some("offpeak-abc")
    );
    assert_eq!(
        resolve(None, "offpeak-"),
        None,
        "the prefix alone names no task"
    );
    assert_eq!(resolve(None, "cmd_1"), None);
}

#[tokio::test]
async fn a_resumed_off_peak_dispatch_hides_offpeak_create_by_its_input_id() {
    let accepted = rust_cli_kernel_api::session_api::Ack::Accepted {
        result: rust_cli_kernel_api::session_api::CommandResult::Done,
    };
    let (_scope, server, kernel) = off_peak_server(accepted);
    let ack = decide(
        &server,
        &command_envelope(
            "offpeak-abc:resume:def",
            "sendText",
            Some("s1"),
            json!({"text": "go"}),
        ),
    )
    .await;
    assert_eq!(ack.status, Status::Accepted);
    let sent = kernel.handle.sent.lock().unwrap();
    let limits = sent.iter().find_map(|command| match command {
        rust_cli_kernel_api::session_api::Command::SubmitWith { execution, .. } => {
            execution.as_ref().map(|execution| execution.limits.clone())
        }
        _ => None,
    });
    assert!(limits.is_some_and(|limits| limits.hides("OffPeakCreate")));
}

/// Fork (off-peak admission follow-ups): a createSession whose `firstInput` carries `modelExecution.offPeak` is refused
/// before anything is created (the spec refuses an off-peak firstInput before admission).
#[tokio::test]
async fn a_create_session_whose_first_input_carries_off_peak_is_refused() {
    let accepted = rust_cli_kernel_api::session_api::Ack::Accepted {
        result: rust_cli_kernel_api::session_api::CommandResult::Done,
    };
    let (_scope, server, kernel) = off_peak_server(accepted);
    let ack = create_session(
        &server,
        &command_envelope(
            "c1",
            "createSession",
            None,
            json!({"workspaceId": "/w", "sessionId": "s3", "firstInput": off_peak_text("exe_1")}),
        ),
    )
    .await;
    assert_eq!(ack.status, Status::Rejected);
    assert_eq!(
        ack.reason_code.as_deref(),
        Some("off_peak_first_input_unsupported")
    );
    assert!(kernel.creates.lock().unwrap().is_empty(), "nothing created");
}

/// Node's v4 create forwards `offPeakToolEnabled: true` to the runtime, which then gets the off-peak port whatever the
/// workspace policy says. A create without it, or with `false`, leaves the session on the policy.
#[tokio::test]
async fn a_v4_create_records_the_sessions_off_peak_flag() {
    let accepted = rust_cli_kernel_api::session_api::Ack::Accepted {
        result: rust_cli_kernel_api::session_api::CommandResult::Done,
    };
    let (_scope, server, _kernel) = off_peak_server(accepted);
    server.context.off_peak.set_policy(false);
    for (session, flag) in [
        ("on", json!(true)),
        ("off", json!(false)),
        ("none", Value::Null),
    ] {
        let mut payload = json!({"workspaceId": "/w", "sessionId": session});
        if !flag.is_null() {
            payload["offPeakToolEnabled"] = flag;
        }
        create_session(
            &server,
            &command_envelope("c1", "createSession", None, payload),
        )
        .await;
    }
    let off_peak = &server.context.off_peak;
    assert!(off_peak.tools_enabled("on"));
    assert!(!off_peak.tools_enabled("off"));
    assert!(!off_peak.tools_enabled("none"));
    off_peak.set_policy(true);
    assert!(off_peak.tools_enabled("none"), "no flag follows the policy");
    assert!(
        off_peak.tools_enabled("off"),
        "Node ignores a false flag, so the policy still applies"
    );
}

/// Fork (off-peak admission follow-ups): an admitted off-peak input whose submit the kernel rejects leaves no pending run
/// behind. Only its turn opens a run, and a refused input has no turn.
#[tokio::test]
async fn a_refused_off_peak_input_leaves_no_pending_run() {
    let rejected = rust_cli_kernel_api::session_api::Ack::Rejected {
        reason: "busy".to_owned(),
    };
    let (_scope, server, _kernel) = off_peak_server(rejected);
    let ack = decide(
        &server,
        &command_envelope("cmd_1", "sendText", Some("s1"), off_peak_text("exe_1")),
    )
    .await;
    assert_eq!(ack.status, Status::Rejected);
    assert_eq!(ack.reason_code.as_deref(), Some("guard.inputRejected"));
    server
        .context
        .off_peak
        .turn_started("s1", "turn_1", Some("cmd_1"));
    assert_eq!(server.context.off_peak.open_session("exe_1"), None);
}

/// The Host sends the first ticket's credentials as `modelExecution.requestAuth`; the admitted run keeps them (Node
/// `initial.requestAuth`), so the first request carries the Coding Plan key.
#[tokio::test]
async fn an_off_peak_input_hands_its_request_auth_to_the_first_ticket() {
    let accepted = rust_cli_kernel_api::session_api::Ack::Accepted {
        result: rust_cli_kernel_api::session_api::CommandResult::Done,
    };
    let (_scope, server, _kernel) = off_peak_server(accepted);
    let mut payload = off_peak_text("exe_1");
    payload["modelExecution"]["requestAuth"] =
        json!({"apiKey": "jwt", "headers": {"X-Coding-Plan-Api-Key": "plan-key"}});
    let ack = decide(
        &server,
        &command_envelope("cmd_1", "sendText", Some("s1"), payload),
    )
    .await;
    assert_eq!(ack.status, Status::Accepted);
    let off_peak = &server.context.off_peak;
    off_peak.turn_started("s1", "turn_1", Some("cmd_1"));
    let crate::off_peak_control::Poll::Ready(ticket) = off_peak.poll_ticket("s1", "exe_1") else {
        panic!("the first ticket is usable");
    };
    let auth = ticket.auth.expect("the input's credentials");
    assert_eq!(auth.headers[0].0, "X-Coding-Plan-Api-Key");
}

/// Node `session-flow.ts` `forceStartNow` with `modelExecution.offPeak`: the input takes the foreground, preempts and
/// starts at once on the run's model. Its run opens when its turn starts (Node `prepareOffPeakTurn`), as for a queued
/// off-peak input; a start that fails leaves nothing behind.
#[tokio::test]
async fn a_start_now_off_peak_input_is_admitted_and_opens_its_run_with_its_turn() {
    let accepted = rust_cli_kernel_api::session_api::Ack::Accepted {
        result: rust_cli_kernel_api::session_api::CommandResult::Done,
    };
    let (_scope, server, kernel) = off_peak_server(accepted);
    let mut payload = off_peak_text("exe_1");
    payload["requestedDelivery"] = json!("startNow");
    let ack = decide(
        &server,
        &command_envelope("cmd_1", "sendText", Some("s1"), payload),
    )
    .await;
    assert_eq!(ack.status, Status::Accepted, "{ack:?}");
    // The submit carries the run's execution and its model in the turn's limits.
    let limits = {
        let sent = kernel.handle.sent.lock().unwrap();
        sent.iter().find_map(|command| match command {
            rust_cli_kernel_api::session_api::Command::SubmitWith { execution, .. } => {
                execution.as_ref().map(|execution| execution.limits.clone())
            }
            _ => None,
        })
    };
    let limits = limits.expect("the input was submitted");
    assert_eq!(limits.off_peak_execution(), Some("exe_1"));
    assert!(limits.off_peak_selection().is_some());
    assert_eq!(server.context.off_peak.open_session("exe_1"), None);
    server
        .context
        .off_peak
        .turn_started("s1", "turn_1", Some("cmd_1"));
    assert_eq!(
        server.context.off_peak.open_session("exe_1").as_deref(),
        Some("s1")
    );
}

#[tokio::test]
async fn a_start_now_off_peak_input_the_kernel_refuses_leaves_no_pending_run() {
    let rejected = rust_cli_kernel_api::session_api::Ack::Rejected {
        reason: "busy".to_owned(),
    };
    let (_scope, server, _kernel) = off_peak_server(rejected);
    let mut payload = off_peak_text("exe_1");
    payload["requestedDelivery"] = json!("startNow");
    let ack = decide(
        &server,
        &command_envelope("cmd_1", "sendText", Some("s1"), payload),
    )
    .await;
    assert_ne!(ack.status, Status::Accepted);
    assert_ne!(
        ack.reason_code.as_deref(),
        Some("off_peak_start_now_unsupported")
    );
    server
        .context
        .off_peak
        .turn_started("s1", "turn_1", Some("cmd_1"));
    assert_eq!(server.context.off_peak.open_session("exe_1"), None);
}

/// Node `acceptOffPeakUserTakeover`: a user input that applies its own model selection while the session has an open
/// run takes the run over. An input with no model of its own, and an input the kernel refuses, do not.
#[tokio::test]
async fn a_user_input_with_its_own_model_takes_the_open_run_over() {
    let accepted = rust_cli_kernel_api::session_api::Ack::Accepted {
        result: rust_cli_kernel_api::session_api::CommandResult::Done,
    };
    let (_scope, server, _kernel) = off_peak_server(accepted);
    server
        .context
        .off_peak
        .start("s1", "exe_1", "oft_1", "tkt_1", "zai", "3105")
        .unwrap();
    let plain = decide(
        &server,
        &command_envelope("cmd_1", "sendText", Some("s1"), json!({"text": "hi"})),
    )
    .await;
    assert_eq!(plain.status, Status::Accepted);
    assert_eq!(server.context.off_peak.user_selection("s1", "exe_1"), None);
    let own = decide(
        &server,
        &command_envelope(
            "cmd_2",
            "sendText",
            Some("s1"),
            json!({"text": "hi", "modelSelection": {"providerId": "zai", "modelId": "glm-user"}}),
        ),
    )
    .await;
    assert_eq!(own.status, Status::Accepted);
    let taken = server
        .context
        .off_peak
        .user_selection("s1", "exe_1")
        .expect("the run was taken over");
    assert_eq!(taken.model, "glm-user");
}

#[tokio::test]
async fn a_refused_user_input_does_not_take_the_run_over() {
    let rejected = rust_cli_kernel_api::session_api::Ack::Rejected {
        reason: "busy".to_owned(),
    };
    let (_scope, server, _kernel) = off_peak_server(rejected);
    server
        .context
        .off_peak
        .start("s1", "exe_1", "oft_1", "tkt_1", "zai", "3105")
        .unwrap();
    let ack = decide(
        &server,
        &command_envelope(
            "cmd_2",
            "sendText",
            Some("s1"),
            json!({"text": "hi", "modelSelection": {"providerId": "zai", "modelId": "glm-user"}}),
        ),
    )
    .await;
    assert_ne!(ack.status, Status::Accepted);
    assert_eq!(server.context.off_peak.user_selection("s1", "exe_1"), None);
    assert_eq!(
        server.context.off_peak.open_session("exe_1").as_deref(),
        Some("s1"),
        "the run is still the run's"
    );
}

/// Fork (off-peak admission follow-ups): the run's execution id is trimmed like the turn's limits
/// (`TurnLimits::with_off_peak_run`), and a blank one is missing identity, refused before admission.
#[tokio::test]
async fn an_off_peak_execution_id_is_trimmed_and_a_blank_one_is_refused() {
    let accepted = rust_cli_kernel_api::session_api::Ack::Accepted {
        result: rust_cli_kernel_api::session_api::CommandResult::Done,
    };
    let (_scope, server, _kernel) = off_peak_server(accepted);
    let blank = decide(
        &server,
        &command_envelope("cmd_1", "sendText", Some("s1"), off_peak_text("  ")),
    )
    .await;
    assert_eq!(blank.status, Status::Failed);
    assert_eq!(
        blank.reason_code.as_deref(),
        Some("off_peak_execution_identity_missing")
    );
    let padded = decide(
        &server,
        &command_envelope("cmd_2", "sendText", Some("s1"), off_peak_text(" exe_1 ")),
    )
    .await;
    assert_eq!(padded.status, Status::Accepted);
    server
        .context
        .off_peak
        .turn_started("s1", "turn_1", Some("cmd_2"));
    assert_eq!(
        server.context.off_peak.open_session("exe_1").as_deref(),
        Some("s1")
    );
}

/// Fork (9.66, divergence 141): the answers of a workflow confirmation window (Node `v4AnswerToPermissionResponse` and
/// `withWorkflowSettingsAdjustment`). Refine with feedback is a Refine, an empty one or another tool's is the ordinary
/// denial, and the settings changed in the window travel with an approval of CreateWorkflow or AmendWorkflow only.
#[test]
fn a_workflow_window_answers_refine_and_carries_the_settings_with_an_approval() {
    use rust_cli_kernel_api::ids::ToolUseId;
    use rust_cli_kernel_api::orchestration::{InteractionRequest, PermissionAnswer};
    let ask = |tool: &str| InteractionRequest::Permission {
        interaction: None,
        origin: None,
        tool_use: ToolUseId::new("toolu_1"),
        tool: tool.to_owned(),
        input: json!({}),
        message: "ask".into(),
        suggestions: Vec::new(),
        rule_seed: None,
        asked_by: None,
        machine: Default::default(),
        once: false,
        independent: false,
        session_allow: true,
        display: None,
    };
    let offered = |tool: &str| Offered::of(&ask(tool)).unwrap().0;
    let content = |value: Value| value.as_object().cloned();

    // Refine: the feedback trimmed, only for the two workflow tools, only when there is some.
    for tool in ["CreateWorkflow", "AmendWorkflow"] {
        assert_eq!(
            permission_answer(
                Some("workflowRefine"),
                offered(tool),
                Some("  split it  "),
                None
            ),
            PermissionAnswer::Refine {
                feedback: "split it".to_owned()
            },
            "{tool}"
        );
        assert_eq!(
            permission_answer(Some("workflowRefine"), offered(tool), Some("   "), None),
            PermissionAnswer::Deny { feedback: None },
            "{tool}: empty feedback"
        );
        assert_eq!(
            permission_answer(Some("workflowRefine"), offered(tool), None, None),
            PermissionAnswer::Deny { feedback: None },
            "{tool}: no feedback"
        );
    }
    assert_eq!(
        permission_answer(
            Some("workflowRefine"),
            offered("Bash"),
            Some("split it"),
            None
        ),
        PermissionAnswer::Deny {
            feedback: Some("split it".to_owned())
        },
        "a forged Refine on another tool is a denial"
    );

    // Settings: both approvals carry them, as the two known keys; a refusal and another tool never do.
    let changed = content(json!({"max_concurrency": 6, "subagent_model": null, "other": 1}));
    let carried = json!({"max_concurrency": 6, "subagent_model": null});
    assert_eq!(
        permission_answer(
            Some("allowOnce"),
            offered("CreateWorkflow"),
            None,
            changed.as_ref()
        ),
        PermissionAnswer::Adjusted {
            adjustments: carried.as_object().cloned().unwrap(),
            answer: Box::new(PermissionAnswer::Allow {
                remember: Vec::new()
            }),
        }
    );
    assert_eq!(
        permission_answer(
            Some("allowSession"),
            offered("AmendWorkflow"),
            None,
            changed.as_ref()
        ),
        PermissionAnswer::Adjusted {
            adjustments: carried.as_object().cloned().unwrap(),
            answer: Box::new(PermissionAnswer::AllowSession),
        }
    );
    assert_eq!(
        permission_answer(
            Some("deny"),
            offered("CreateWorkflow"),
            None,
            changed.as_ref()
        ),
        PermissionAnswer::Deny { feedback: None }
    );
    assert_eq!(
        permission_answer(Some("allowOnce"), offered("Bash"), None, changed.as_ref()),
        PermissionAnswer::Allow {
            remember: Vec::new()
        }
    );
    let unknown = content(json!({"other": 1}));
    assert_eq!(
        permission_answer(
            Some("allowOnce"),
            offered("CreateWorkflow"),
            None,
            unknown.as_ref()
        ),
        PermissionAnswer::Allow {
            remember: Vec::new()
        },
        "a reply with no known key is no adjustment"
    );
}

/// A `sendText` input carrying a shared context ref (`context_refs`, the v4 payload's key).
fn context_text(delivery: &str) -> Value {
    json!({
        "text": "go on", "requestedDelivery": delivery,
        "context_refs": [{"kind": "shared_context_import", "context_id": "ctx-1"}],
    })
}

/// A server whose store holds a pending shared context `ctx-1` in session `s1`.
async fn context_server(
    ack: rust_cli_kernel_api::session_api::Ack,
) -> (
    rust_cli_base::TaskScope,
    Server,
    std::sync::Arc<OffPeakKernel>,
) {
    use rust_cli_kernel_api::store::StoreQueries as _;
    let (scope, server, kernel) = off_peak_server(ack);
    let provenance = json!({
        "shareId": "share1", "contextId": "ctx-1", "shareUrl": "https://example.com/cn/share/a",
        "status": "pending",
    });
    kernel
        .store
        .import_shared_context(
            &SessionId::new("s1"),
            &rust_cli_kernel_api::store::SharedContextImport {
                title: "Shared".to_owned(),
                created_at: None,
                markdown: "context".to_owned(),
                provenance: provenance.as_object().cloned().unwrap(),
            },
        )
        .await
        .unwrap();
    (scope, server, kernel)
}

fn status_of(kernel: &OffPeakKernel) -> Option<String> {
    kernel.store.shared_status(&SessionId::new("s1"), "ctx-1")
}

fn accepted() -> rust_cli_kernel_api::session_api::Ack {
    rust_cli_kernel_api::session_api::Ack::Accepted {
        result: rust_cli_kernel_api::session_api::CommandResult::Done,
    }
}

/// Node `inputIntentMetadata`: `sharedContextRefs` is the key before the source (after the attachment refs and the
/// Gen UI state), as sent.
#[test]
fn a_shared_context_ref_is_stored_on_the_intent() {
    let envelope: Envelope = serde_json::from_value(json!({
        "commandId": "c1", "clientId": "client", "sessionId": "s1", "type": "sendText", "payload": {},
    }))
    .unwrap();
    let input: Input = serde_json::from_value(json!({
        "text": "hi", "genUiContext": [],
        "context_refs": [{"kind": "shared_context_import", "context_id": "ctx-1"}],
        "source": {"kind": "extension", "pluginId": "p"},
    }))
    .unwrap();
    let intent = input_intent(
        &envelope,
        &input,
        QueuedKind::Text,
        None,
        ("queue", "queue"),
        (1, 1),
    );
    let keys: Vec<&str> = intent.fields().keys().map(String::as_str).collect();
    let tail = &keys[keys.len() - 3..];
    assert_eq!(tail, ["admittedDelivery", "sharedContextRefs", "source"]);
    assert_eq!(
        intent.fields()["sharedContextRefs"],
        json!([{"kind": "shared_context_import", "context_id": "ctx-1"}])
    );
}

/// Admits `payload` as a `sendText` of the session `s1` while its turn runs, so the input is queued.
async fn send_while_running(server: &Server, payload: Value) -> Ack {
    let live = server
        .live(&SessionId::new("s1"))
        .await
        .expect("the kernel opens s1");
    send_text(
        server,
        &live,
        &command_envelope("c1", "sendText", Some("s1"), payload),
        QueuedKind::Text,
        crate::projection::state::Phase::Running,
        0,
        None,
    )
    .await
}

/// A queued input reserves the context (`pending` to `reserved`, the queue item as `sourceId`) before it is admitted.
#[tokio::test]
async fn a_queued_input_reserves_its_shared_context() {
    let (_scope, server, kernel) = context_server(accepted()).await;
    let ack = send_while_running(&server, context_text("queue")).await;
    assert_eq!(ack.status, Status::Accepted, "{ack:?}");
    assert_eq!(status_of(&kernel).as_deref(), Some("reserved"));
}

/// An input that starts at once is not reserved: it attaches when its message is stored.
#[tokio::test]
async fn a_start_now_input_leaves_its_shared_context_pending() {
    let (_scope, server, kernel) = context_server(accepted()).await;
    let ack = decide(
        &server,
        &command_envelope("c1", "sendText", Some("s1"), context_text("startNow")),
    )
    .await;
    assert_eq!(ack.status, Status::Accepted, "{ack:?}");
    assert_eq!(status_of(&kernel).as_deref(), Some("pending"));
}

/// A context that is no longer pending refuses the queued input as Node's thrown error does, and nothing is sent.
#[tokio::test]
async fn a_queued_input_for_a_taken_context_is_refused() {
    use rust_cli_kernel_api::store::StoreQueries as _;
    let (_scope, server, kernel) = context_server(accepted()).await;
    kernel
        .store
        .transition_shared_context(
            &SessionId::new("s1"),
            &rust_cli_kernel_api::store::SharedContextTransition {
                context_id: "ctx-1".to_owned(),
                expected: vec!["pending".to_owned()],
                status: "discarded".to_owned(),
                source_id: None,
            },
        )
        .await
        .unwrap();
    let ack = send_while_running(&server, context_text("queue")).await;
    assert_eq!(ack.status, Status::Failed, "{ack:?}");
    assert_eq!(
        ack.reason_code.as_deref(),
        Some("fault.command.executionFailed")
    );
    assert_eq!(
        ack.message.as_deref(),
        Some("fault.command.sharedContextNotAttachable")
    );
    assert!(kernel.handle.sent.lock().unwrap().is_empty());
}

/// The kernel refuses the admitted input: the reservation goes back to `pending` (Node `cancelInputCommand`).
#[tokio::test]
async fn a_refused_queued_input_gives_its_context_back() {
    let rejected = rust_cli_kernel_api::session_api::Ack::Rejected {
        reason: "busy".to_owned(),
    };
    let (_scope, server, kernel) = context_server(rejected).await;
    let ack = send_while_running(&server, context_text("queue")).await;
    assert_eq!(ack.status, Status::Rejected, "{ack:?}");
    assert_eq!(status_of(&kernel).as_deref(), Some("pending"));
}

/// Node `discardSharedContext`: a pending context is discarded (an accepted answer without a result).
#[tokio::test]
async fn a_pending_shared_context_is_discarded() {
    let (_scope, server, kernel) = context_server(accepted()).await;
    let ack = decide(
        &server,
        &command_envelope(
            "c1",
            "discardSharedContext",
            Some("s1"),
            json!({"contextId": "ctx-1"}),
        ),
    )
    .await;
    assert_eq!(ack.status, Status::Accepted, "{ack:?}");
    assert_eq!(ack.result, None);
    assert_eq!(status_of(&kernel).as_deref(), Some("discarded"));
}

/// A context that is reserved, already discarded or unknown is refused with Node's text and left alone.
#[tokio::test]
async fn a_context_that_is_not_pending_is_not_discarded() {
    use rust_cli_kernel_api::store::StoreQueries as _;
    let (_scope, server, kernel) = context_server(accepted()).await;
    kernel
        .store
        .transition_shared_context(
            &SessionId::new("s1"),
            &rust_cli_kernel_api::store::SharedContextTransition {
                context_id: "ctx-1".to_owned(),
                expected: vec!["pending".to_owned()],
                status: "reserved".to_owned(),
                source_id: Some("queue_x".to_owned()),
            },
        )
        .await
        .unwrap();
    for context in ["ctx-1", "other"] {
        let ack = decide(
            &server,
            &command_envelope(
                "c1",
                "discardSharedContext",
                Some("s1"),
                json!({"contextId": context}),
            ),
        )
        .await;
        assert_eq!(ack.status, Status::Failed, "{ack:?}");
        assert_eq!(
            ack.reason_code.as_deref(),
            Some("fault.command.inputRejected")
        );
        assert_eq!(
            ack.message.as_deref(),
            Some("shared context is not pending")
        );
    }
    assert_eq!(status_of(&kernel).as_deref(), Some("reserved"));
}

/// The status the live snapshot shows for the session's share, once the pump has published it.
async fn shown_status(server: &Server, wanted: &str) -> Option<String> {
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    for _ in 0..100 {
        let shown = live.sink.snapshot()["sharedContextImport"]["status"]
            .as_str()
            .map(str::to_owned);
        if shown.as_deref() == Some(wanted) {
            return shown;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    live.sink.snapshot()["sharedContextImport"]["status"]
        .as_str()
        .map(str::to_owned)
}

/// The share's state is in the snapshot of the opened session, follows a reservation and a release, and a discard.
#[tokio::test]
async fn the_snapshot_follows_the_reserve_the_release_and_the_discard() {
    let (_scope, server, _kernel) = context_server(accepted()).await;
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    assert_eq!(
        live.sink.snapshot()["sharedContextImport"],
        json!({"contextId": "ctx-1", "title": "Shared", "shareUrl": "https://example.com/cn/share/a", "status": "pending"})
    );
    let ack = send_while_running(&server, context_text("queue")).await;
    assert_eq!(ack.status, Status::Accepted, "{ack:?}");
    assert_eq!(
        shown_status(&server, "reserved").await.as_deref(),
        Some("reserved")
    );

    let rejected = rust_cli_kernel_api::session_api::Ack::Rejected {
        reason: "busy".to_owned(),
    };
    let (_scope, server, _kernel) = context_server(rejected).await;
    send_while_running(&server, context_text("queue")).await;
    assert_eq!(
        shown_status(&server, "pending").await.as_deref(),
        Some("pending")
    );

    let (_scope, server, _kernel) = context_server(accepted()).await;
    decide(
        &server,
        &command_envelope(
            "c1",
            "discardSharedContext",
            Some("s1"),
            json!({"contextId": "ctx-1"}),
        ),
    )
    .await;
    assert_eq!(
        shown_status(&server, "discarded").await.as_deref(),
        Some("discarded")
    );
}

/// Node's `sharedContextRefSchema` is `context_id: z.string().trim().min(1)`: the id is trimmed before it is used and
/// stored, and a blank one is an invalid payload.
#[tokio::test]
async fn a_context_id_is_trimmed_and_a_blank_one_is_refused() {
    let (_scope, server, kernel) = context_server(accepted()).await;
    let padded = json!({
        "text": "go on", "requestedDelivery": "queue",
        "context_refs": [{"kind": "shared_context_import", "context_id": "  ctx-1 "}],
    });
    let ack = send_while_running(&server, padded).await;
    assert_eq!(ack.status, Status::Accepted, "{ack:?}");
    assert_eq!(status_of(&kernel).as_deref(), Some("reserved"));

    let (_scope, server, kernel) = context_server(accepted()).await;
    let blank = json!({
        "text": "go on", "requestedDelivery": "queue",
        "context_refs": [{"kind": "shared_context_import", "context_id": "   "}],
    });
    let ack = send_while_running(&server, blank).await;
    assert_eq!(ack.status, Status::Rejected, "{ack:?}");
    assert_eq!(ack.reason_code.as_deref(), Some("proto.invalidPayload"));
    assert!(kernel.handle.sent.lock().unwrap().is_empty());
}

/// `discardSharedContext.contextId` is trimmed the same way.
#[tokio::test]
async fn a_discarded_context_id_is_trimmed_and_a_blank_one_is_refused() {
    let (_scope, server, kernel) = context_server(accepted()).await;
    let ack = decide(
        &server,
        &command_envelope(
            "c1",
            "discardSharedContext",
            Some("s1"),
            json!({"contextId": " ctx-1  "}),
        ),
    )
    .await;
    assert_eq!(ack.status, Status::Accepted, "{ack:?}");
    assert_eq!(status_of(&kernel).as_deref(), Some("discarded"));
    let ack = decide(
        &server,
        &command_envelope(
            "c2",
            "discardSharedContext",
            Some("s1"),
            json!({"contextId": "  "}),
        ),
    )
    .await;
    assert_eq!(ack.status, Status::Rejected, "{ack:?}");
    assert_eq!(ack.reason_code.as_deref(), Some("proto.invalidPayload"));
}
