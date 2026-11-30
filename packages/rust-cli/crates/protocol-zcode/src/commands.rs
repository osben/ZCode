//! 命令的处理（[`crate::inbox`] 的裁决与转交）：P1 的五个命令。

use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::dynamic_workflow::{DynamicWorkflowMode, resolve_gate};
use rust_cli_kernel_api::ids::{CommandId, InteractionId, SessionId, ToolUseId};
use rust_cli_kernel_api::incognito::IncognitoProfile;
use rust_cli_kernel_api::interaction::PermissionAnswer;
use rust_cli_kernel_api::message::ContentBlock;
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::orchestration::InteractionRequest;
use rust_cli_kernel_api::permission::{ExecutionState, PermissionMode};
use rust_cli_kernel_api::session_api::{
    Ack as KernelAck, Command, CommandEnvelope, CommandResult, CreateSession, Delivery,
    InputExecution, QueuedKind, SessionHandle,
};
use rust_cli_kernel_api::turn_limits::TurnLimits;
use rust_cli_protocol_core::rpc::RpcError;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::inbound::Inbound;
use crate::inbox::{self, Ack, Envelope, Status};
use crate::projection::InputMeta;
use crate::projection::state::{Followup, Phase};
use crate::server::{Server, kernel_error};

/// App 的模型选择（`modelSelectionSchema`）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppSelection {
    provider_id: String,
    model_id: String,
    #[serde(default)]
    options: AppSelectionOptions,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppSelectionOptions {
    reasoning_level: Option<String>,
}

/// App 的模型选择 → 内核的选择。原样留着 JSON（排队项照原样带回去），用时再解。
pub(crate) fn selection(value: Option<&Value>) -> Option<ModelSelection> {
    let chosen: AppSelection = serde_json::from_value(value?.clone()).ok()?;
    Some(ModelSelection {
        reasoning: chosen.options.reasoning_level,
        ..ModelSelection::new(chosen.provider_id, chosen.model_id)
    })
}

pub(crate) use rust_cli_kernel_api::permission::resolve_execution;

/// 一次输入（sendText 的 payload、createSession 的 firstInput；只取用到的字段）。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Input {
    pub(crate) text: Option<String>,
    pub(crate) model_selection: Option<Value>,
    mode: Option<String>,
    plan_enabled: Option<bool>,
    input_origin: Option<String>,
    requested_delivery: Option<Requested>,
    /// Fork: App attachment refs (`attachmentRefSchema`), expanded in [`crate::attachments::content`].
    #[serde(default)]
    attachments: Vec<Value>,
    /// Fork: the client's answer to a paused queue (`inputRouting.mode = choice`), see [`held_queue_choice`].
    held_queue_disposition: Option<HeldDisposition>,
    /// Fork: the queue the client confirmed, as `queueItemId`s; a changed queue makes the confirmation stale.
    expected_held_queue_item_ids: Option<Vec<String>>,
    /// Fork: selections quoted from the conversation, as sent (absent, `[]` or quotes); they travel in the input
    /// intent ([`input_intent`]).
    conversation_quotes: Option<Vec<rust_cli_kernel_api::conversation_quote::Quote>>,
    /// Fork: a bot-group input's source (`botGroupSourceSchema`, checked by the inbound schema), stored on the intent as
    /// sent (specs/fork-rust-topic-resource.md): `ReadTopicResource` reads its authorization and rows show it.
    bot_group_source: Option<Value>,
    /// B4: the input's structured source (`conversationInputSourceSchema`, e.g. `{kind: "extension", pluginId}`). The
    /// inbound schema checks its shape before this is read; it is copied onto the intent as it is ([`input_intent`]).
    source: Option<Value>,
    /// Gen UI widget state (`genUiContext`): checked by the inbound schema and `gen_ui_context::validate`, kept on the
    /// intent as sent (`[]` included, like Node's `!== undefined`) and rendered by the request normalizer.
    gen_ui_context: Option<Value>,
    /// Fork: the shared context this input attaches (`context_refs`, snake_case in the v4 payload; at most one
    /// `shared_context_import` ref). It goes on the intent as `sharedContextRefs` (Node `inputIntentMetadata`) and
    /// attaches the context when the input's message is stored (specs/fork-rust-imported-history.md).
    #[serde(rename = "context_refs")]
    context_refs: Option<Vec<Value>>,
    /// Fork: the scheduled automation that dispatched this input (specs/fork-rust-automations.md, slice 1). With
    /// `toolDisallowlist` it limits the turn the input opens ([`TurnLimits`]), never the session.
    automation_id: Option<String>,
    #[serde(default)]
    tool_disallowlist: Vec<String>,
    /// Fork: the off-peak task whose run this input is (specs/fork-rust-automations.md, slice 3). It hides OffPeakCreate
    /// on the turn it opens ([`TurnLimits`]); the run itself is admitted by `admit_off_peak_run`.
    off_peak_task_id: Option<String>,
    /// Fork: `modelExecution` (slice 3 layer B). Only its `offPeak` run is read: the run opens when the input is
    /// admitted, and the turn's limits name its execution.
    model_execution: Option<ModelExecutionInput>,
}

/// Fork: the `modelExecution` of an input (Node `ModelExecutionContext`); only `offPeak` is ported.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelExecutionInput {
    #[serde(default)]
    off_peak: Option<OffPeakRunInput>,
    /// The first ticket's credentials (`modelExecution.requestAuth`, checked by the inbound schema).
    #[serde(default)]
    request_auth: Option<Value>,
}

/// Fork: the off-peak run an input opens (`modelExecution.offPeak`, checked by the inbound schema).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OffPeakRunInput {
    execution_id: String,
    ticket_id: String,
    provider_error_code: String,
}

/// Fork: `heldQueueDisposition` (`command.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum HeldDisposition {
    ClearQueueAndSend,
    KeepQueueAndSend,
}

/// sendText 要的投递（`requestedDelivery`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Requested {
    StartNow,
    Queue,
    Guide,
}

impl Requested {
    fn as_str(self) -> &'static str {
        match self {
            Self::StartNow => "startNow",
            Self::Queue => "queue",
            Self::Guide => "guide",
        }
    }
}

/// Fork: Node forwards `offPeakToolEnabled` on a v4 create only when it is `true` (`v4-bridge.ts`), and the runtime
/// gets its off-peak port then or when the workspace policy is on. Recorded before the session opens.
fn record_off_peak_flag(server: &Server, id: &SessionId, flag: Option<bool>) {
    if flag == Some(true) {
        server
            .context
            .off_peak
            .set_session_enabled(id.as_str(), true);
    }
}

/// createSession 的 payload。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionPayload {
    session_id: Option<String>,
    workspace_id: Option<String>,
    first_input: Option<Input>,
    /// Fork: durable first submission (crate::preparation).
    submission_preparation: Option<SubmissionPreparation>,
    prepared_session_id: Option<String>,
    expected_submission_id: Option<String>,
    expected_first_input_command_id: Option<String>,
    #[serde(default)]
    config: SessionConfig,
    /// Fork: the incognito profile (strict; parsed by [`incognito_of`]). An explicit `null` is kept as present, so it
    /// is refused like Node's `incognitoProfileSchema.optional()` instead of creating a normal session.
    #[serde(default, deserialize_with = "present")]
    incognito: Option<Value>,
    /// Fork: execution worktree (crate::worktree). An incognito profile cannot ride on its preparation.
    worktree_preparation: Option<crate::worktree::Request>,
    expected_attempt_id: Option<String>,
    execution_worktree: Option<crate::worktree::Requested>,
    /// B1.1 (specs/fork-rust-agent-parity.md): the managed-worktree create fields (upstream 3.18's wire shape,
    /// `create-session-command.ts`). `cwd` is the session's worktree root — the Host worktree service created it
    /// (`git worktree add` runs there, never here) — and maps onto the execution-worktree route in
    /// [`create_session_with`]. A present `null` is not an absent field: Node's zod takes
    /// `z.string().trim().min(1).optional()` (undefined only; the generated inbound schema agrees: type string),
    /// so the typed parse refuses one instead of reading it as absent.
    #[serde(default, deserialize_with = "typed_cwd")]
    cwd: Option<String>,
    /// `worktreeCreation` (Node `worktreeCreationRecordSchema`, strict): the creation fact the session stores as
    /// its `worktree_creation` timeline marker (crate::worktree). `ref` is nullable — the user's start point, null
    /// for the source directory's HEAD.
    #[serde(default, deserialize_with = "typed_creation")]
    worktree_creation: Option<crate::worktree::Creation>,
    /// Fork: the Host's dynamic-workflow rollout fields for the record (specs/fork-rust-workflow-engine.md 9.2). Both
    /// are resolved with the cached fact by `resolve_gate`; the inbound schema has already refused other values.
    dynamic_workflow_enabled: Option<bool>,
    dynamic_workflow_mode: Option<DynamicWorkflowMode>,
    /// Fork: the session's own off-peak tool flag (Node `offPeakToolEnabled`; only `true` is forwarded to the runtime).
    off_peak_tool_enabled: Option<bool>,
}

/// B1: the shared `guard.worktreeCwdLocalOnly` refusal (Node `resolveWorkspaceRefFromId` then
/// `workspaceRefWithCwd`): a well-formed remote identity refuses the local-only rule, a malformed
/// `remote:` key refuses at resolution. One owner because the message texts are Node-contract
/// surfaces asserted by tests (create + fork).
pub(crate) fn refuse_remote_cwd(envelope: &Envelope, workspace: &str) -> Ack {
    let (reason, message) =
        if rust_cli_kernel_api::remote_identity::is_remote_workspace_identity(workspace) {
            (
                "guard.worktreeCwdLocalOnly",
                format!("session cwd override only supports local workspaces: {workspace}"),
            )
        } else {
            (
                "fault.command.executionFailed",
                format!("Invalid remote workspace identity: {workspace}"),
            )
        };
    Ack::refused(&envelope.command_id, Status::Failed, reason, message, 0)
}

/// Fork: a field that is present, `null` included, reads as `Some` (a missing field takes the serde default).
pub(crate) fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// B1.1: a typed field that is present — a missing field takes the serde default (`None`), while any value the
/// type refuses fails the payload parse. A present `null` is refused, not read as absent: Node's zod
/// `.optional()` takes `undefined` only, and the generated inbound schema (type string / object) agrees, so a
/// null never reaches a handler there either.
pub(crate) fn typed<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: serde::de::DeserializeOwned,
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    serde_json::from_value(value)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

/// B1.1: [`typed`] for `cwd` — Node `z.string().trim().min(1)`: the trimmed non-empty string, refused
/// empty/whitespace-only, and named in the message when refused (the shared wrapper stays generic).
fn typed_cwd<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value: Option<String> = typed(deserializer)?;
    match value {
        Some(cwd) => trimmed_non_empty(&cwd, "cwd").map(Some),
        None => Ok(None),
    }
}

/// B1: Node `z.string().trim().min(1)` — the trimmed non-empty string, refused with the field
/// named. One owner for the create (`cwd`) and fork (`targetCwd.*`) wire rule.
pub(crate) fn trimmed_non_empty<E: serde::de::Error>(text: &str, field: &str) -> Result<String, E> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Err(E::custom(format!("{field} must be a non-empty string")))
    } else {
        Ok(trimmed.to_owned())
    }
}

/// B1.1: [`typed`] for `worktreeCreation` (crate::worktree::Creation).
fn typed_creation<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<crate::worktree::Creation>, D::Error> {
    // The field is named in the message: the shared wrapper's raw serde text is ambiguous here.
    typed(deserializer)
        .map_err(|error| serde::de::Error::custom(format!("worktreeCreation: {error}")))
}

/// Fork: the requested incognito profile. An invalid profile refuses the command before any row exists, so it never
/// runs as a normal session (specs/fork-rust-agent-parity.md, "Incognito sessions").
fn incognito_of(
    envelope: &Envelope,
    payload: &CreateSessionPayload,
) -> Result<Option<IncognitoProfile>, Box<Ack>> {
    let invalid = |message: String| {
        Box::new(Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            message,
            0,
        ))
    };
    let Some(value) = &payload.incognito else {
        return Ok(None);
    };
    // Node: the reserved worktree row has no profile, so the profile must ride on the activation instead.
    if payload.worktree_preparation.is_some() {
        return Err(invalid(
            "worktree preparation cannot include an incognito profile; send it on the activation createSession"
                .to_owned(),
        ));
    }
    IncognitoProfile::from_wire(value)
        .map(Some)
        .map_err(invalid)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubmissionPreparation {
    submission_id: String,
}

/// createSession 的 `config`。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionConfig {
    model_selection: Option<Value>,
    mode: Option<String>,
    plan_enabled: Option<bool>,
    followup_mode: Option<Followup>,
}

/// resolveInteraction 的 payload。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolvePayload {
    interaction_id: String,
    answer: AnswerPayload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerPayload {
    option_id: Option<String>,
    free_text: Option<String>,
    /// Fork: the elicitation dialog's answer to a question or plan approval (projection/elicitation.rs).
    action: Option<String>,
    content: Option<serde_json::Map<String, Value>>,
}

/// setFollowupMode 的 payload。
#[derive(Deserialize)]
struct FollowupPayload {
    mode: Followup,
}

/// 解 payload（已经过 schema，失败只会是 schema 与这里的结构不一致）：解不出时按 payload 不合规拒绝。
pub(crate) fn payload<P: DeserializeOwned>(envelope: &Envelope) -> Result<P, Box<Ack>> {
    serde_json::from_value(envelope.payload.clone()).map_err(|error| {
        Box::new(Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            format!("Invalid {} payload: {error}", envelope.kind),
            0,
        ))
    })
}

/// 内核的回执 → 命令的 ACK：接受是 `accepted`，重复是同一个标成 duplicate，拒绝按 `refused` 给出。
pub(crate) fn ack_of(kernel: KernelAck, accepted: Ack, refused: impl FnOnce(String) -> Ack) -> Ack {
    match kernel {
        KernelAck::Accepted { .. } => accepted,
        KernelAck::Duplicate => inbox::duplicate(&accepted),
        KernelAck::Rejected { reason } => refused(reason),
    }
}

pub(crate) async fn send(handle: &dyn SessionHandle, id: &str, command: Command) -> KernelAck {
    handle
        .send(CommandEnvelope {
            id: CommandId::new(id),
            command,
        })
        .await
}

pub(crate) fn unsupported(envelope: &Envelope, revision: u64) -> Ack {
    tracing::info!(event = "protocol.command.unsupported", kind = %envelope.kind, "command is not supported by this agent");
    Ack::refused(
        &envelope.command_id,
        Status::Rejected,
        "proto.unsupportedCommand",
        format!("{} is not supported by this agent yet", envelope.kind),
        revision,
    )
}

pub async fn command(server: &Server, params: Value) -> Result<Value, RpcError> {
    let envelope: Envelope = serde_json::from_value(params.clone())
        .map_err(|error| RpcError::invalid_params(format!("Invalid command envelope: {error}")))?;
    let key = inbox::key(envelope.session_id.as_deref(), &envelope.command_id);
    let known = server.remembered.lock_unpoisoned().get(&key).cloned();
    if let Some(known) = known {
        return Ok(inbox::duplicate(&known).to_value());
    }
    let ack = match Inbound::get().command(&params) {
        Err(message) => Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            message,
            0,
        ),
        Ok(()) => decide(server, &envelope).await,
    };
    // Fork (specs/fork-rust-project-memory.md, slice 1): an accepted command carries the session's frozen Host memory
    // switch (Node `getSessionMemoryEnabled`); before the ACK is remembered, so a duplicate replays the same value.
    let ack = crate::host_memory::stamp_ack(&server.context, &envelope, ack);
    // Like Node (`remember: false`), a stale ack is not remembered: a resend of the same command
    // after the client caught up is decided again instead of replaying the stale verdict.
    if !matches!(ack.status, Status::Duplicate | Status::Stale) {
        server.remembered.lock_unpoisoned().put(key, ack.clone());
    }
    // 命令事实（G2）：会话命令照 Node 的格式落库；写失败只记日志，ACK 照常回。
    // Fork: a deleted session has no record store left for its delete fact.
    if let Some(session) = &envelope.session_id
        && ack.is_fact()
        && envelope.kind != "deleteSession"
        && let Err(error) = server
            .kernel
            .queries()
            .put_record(&SessionId::new(session), &inbox::fact(&ack))
            .await
    {
        tracing::warn!(event = "protocol.command_fact.failed", error = %error, "writing the command fact failed");
    }
    Ok(ack.to_value())
}

pub(crate) async fn decide(server: &Server, envelope: &Envelope) -> Ack {
    if envelope.kind == "createSession" {
        return create_session(server, envelope).await;
    }
    let Some(session) = envelope.session_id.as_deref() else {
        return Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.sessionRequired",
            "this command needs a sessionId",
            0,
        );
    };
    if let Some(ack) = crate::worktree::refuse_before_activation(server, envelope, session).await {
        return ack;
    }
    let live = match server.live(&SessionId::new(session)).await {
        Ok(live) => live,
        Err(error) => {
            return Ack::refused(
                &envelope.command_id,
                Status::Rejected,
                "proto.sessionNotFound",
                kernel_error(&error).message,
                0,
            );
        }
    };
    let (phase, revision) = live.sink.status();
    let handle = live.handle.as_ref();
    match envelope.kind.as_str() {
        "sendText" | "sendGoalCommand" => {
            let kind = if envelope.kind == "sendGoalCommand" {
                QueuedKind::Goal
            } else {
                QueuedKind::Text
            };
            // Fork (W7-11, 9.44): a sent text is the user's own prompt (the internal inputs of Node's queue, the subagent and
            // background ones, never arrive here). It resets the session's blocked-run reminders (Node `userSpoke`), and a
            // `/workflow` text activates an on-demand session's workflow tools before its turn can reach the model (Node
            // activates it in the turn; a refused input still activates here). Peeked from the raw payload, as the file's
            // other pre-checks are, so the command path does not parse the whole input.
            if kind == QueuedKind::Text {
                if let Some(reminders) = server.context.workflow_reminders() {
                    reminders.user_spoke(session);
                }
                let text = envelope.payload.get("text").and_then(Value::as_str);
                if text.is_some_and(crate::fork::workflow_activation::is_workflow_command) {
                    crate::fork::workflow_activation::on_command(server, &SessionId::new(session))
                        .await;
                }
            }
            // Node `forceStartNow`: every explicit `startNow` text takes the foreground lease, whatever the projected
            // phase (an idle projection may lag behind a promotion that holds the lease).
            let ack = if kind == QueuedKind::Text && requests_start_now(envelope) {
                // An off-peak input is admitted inside `send_text` after the preemption settled, so its run opens
                // with its own turn (Node `prepareOffPeakTurn`) and a refused start withdraws it.
                send_text_now(server, &live, envelope, phase, revision).await
            } else {
                send_text(server, &live, envelope, kind, phase, revision, None).await
            };
            if ack.status == Status::Accepted {
                complete_first_submission(server, &live, envelope).await;
                // Fork: Node re-reads the workspace trust banners on each real user input.
                crate::fork::workspace_trust::refresh_after_input(server, &SessionId::new(session));
            }
            ack
        }
        "stop" => stop(handle, &live.sink, envelope, phase, revision).await,
        "resolveInteraction" => resolve(server, handle, &live.sink, envelope, revision).await,
        "setFollowupMode" => set_followup(server, handle, &live, envelope).await,
        // Fork: command kinds ported for desktop parity (specs/fork-rust-agent-parity.md).
        _ => match crate::fork::commands::decide(server, &live, envelope, phase, revision).await {
            Some(ack) => ack,
            None => unsupported(envelope, revision),
        },
    }
}

/// Fork: what a create does with an id that already exists.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Existing {
    /// The v4 rule: an untouched prewarm is repeated ([`crate::preparation::recreate_existing`]).
    Repeat,
    /// The legacy `session/create` rule (Node `createSessionWith`): any existing id, live or stored, is refused.
    Refuse,
}

pub(crate) async fn create_session(server: &Server, envelope: &Envelope) -> Ack {
    create_session_with(server, envelope, Existing::Repeat).await
}

pub(crate) async fn create_session_with(
    server: &Server,
    envelope: &Envelope,
    existing_id: Existing,
) -> Ack {
    let payload: CreateSessionPayload = match payload(envelope) {
        Ok(payload) => payload,
        Err(ack) => return *ack,
    };
    // Fork (slice 3 layer B): a firstInput opens no off-peak run, so it is refused before anything is created or claimed
    // (on every create route; the refusal used to come after the session existed).
    if let Some(first) = payload.first_input.as_ref()
        && first
            .model_execution
            .as_ref()
            .and_then(|execution| execution.off_peak.as_ref())
            .is_some()
    {
        return Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "off_peak_first_input_unsupported",
            "off_peak_first_input_unsupported".to_owned(),
            0,
        );
    }
    // Fork: Node `sessionCreationIds`. The explicit id is claimed before any await, so a permanent deletion of that id
    // sees the create as busy and a second create for it is refused (Node's "sessionId already exists").
    let _creation = match payload.session_id.as_deref() {
        Some(id) => match server.in_flight.claim_creation(id) {
            Some(claim) => Some(claim),
            None => {
                return Ack::refused(
                    &envelope.command_id,
                    Status::Rejected,
                    "proto.invalidPayload",
                    "sessionId already exists".to_owned(),
                    0,
                );
            }
        },
        None => None,
    };
    // B1.1 (specs/fork-rust-agent-parity.md): the managed-worktree fields are admitted in Node's order. First
    // `session-mgmt.ts`: "worktreeCreation requires cwd" — the record names the directory `cwd` points at, so it
    // cannot ride without one (Node refuses before `runActivation`; nothing is persisted from the envelope).
    if payload.worktree_creation.is_some() && payload.cwd.is_none() {
        return Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            "worktreeCreation requires cwd".to_owned(),
            0,
        );
    }
    // Then Node `workspaceRefWithCwd` (`zcode-protocol/workspace.ts`): a session cwd is a local directory, so a
    // remote workspace identity is structured refusal, not an attempt to resolve the remote directory. Node
    // resolves the id first (`resolveWorkspaceRefFromId`): a malformed `remote:` key fails there, fail-closed.
    if payload.cwd.is_some()
        && let Some(workspace) = payload.workspace_id.as_deref()
        && workspace.starts_with("remote:")
    {
        return refuse_remote_cwd(envelope, workspace);
    }
    // The activation routes (preparedSessionId) name their own worktree in the marker's data; an
    // admitted cwd is silently dropped there and its creation fact never persists, so a sender
    // combining the two shapes is refused instead (B1.1; the Host never combines the shapes, so the
    // refusal guards only a sender that does).
    if payload.prepared_session_id.is_some()
        && (payload.cwd.is_some() || payload.worktree_creation.is_some())
    {
        return Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            "cwd/worktreeCreation cannot ride a preparedSessionId activation".to_owned(),
            0,
        );
    }
    let incognito = match incognito_of(envelope, &payload) {
        Ok(incognito) => incognito,
        Err(ack) => return *ack,
    };
    if let Some(preparation) = &payload.submission_preparation {
        return reserve_submission(
            server,
            envelope,
            (&payload, incognito),
            &preparation.submission_id,
        )
        .await;
    }
    if let Some(request) = &payload.worktree_preparation {
        return prepare_worktree(server, envelope, &payload, request).await;
    }
    if let (Some(prepared), Some(expected)) = (
        payload.prepared_session_id.as_deref(),
        payload.expected_submission_id.as_deref(),
    ) {
        return activate_submission(server, envelope, (&payload, incognito), prepared, expected)
            .await;
    }
    if let Some(prepared) = payload.prepared_session_id.as_deref() {
        let config = &payload.config;
        let empty = Input::default();
        let first = payload.first_input.as_ref().unwrap_or(&empty);
        // Refused before anything moves, so a malformed attachment leaves the prepared session as it was.
        let refs = match crate::attachments::parse_refs(&first.attachments) {
            Ok(refs) => refs,
            Err(error) => {
                return Ack::refused(
                    &envelope.command_id,
                    Status::Rejected,
                    "proto.invalidPayload",
                    error.message,
                    0,
                );
            }
        };
        // Resolved before the session moves: text material that cannot be written refuses the command first.
        let content =
            match first_content(server, envelope, &SessionId::new(prepared), first, refs).await {
                Ok(content) => content,
                Err(ack) => return *ack,
            };
        // Node `runActivation`: SessionStart (Node runs it in the first turn) sees the draft's config, and the first
        // input follows the move into the worktree.
        // Fork (W7-1, spec 9.2): past the attachment refusals above; the activation itself may still refuse.
        record_off_peak_flag(
            server,
            &SessionId::new(prepared),
            payload.off_peak_tool_enabled,
        );
        record_workflow_gate(
            server,
            &SessionId::new(prepared),
            payload.dynamic_workflow_enabled,
            payload.dynamic_workflow_mode,
        );
        // Fork (W7-11, 9.44, divergence 494): a `/workflow` first input activates the prepared session's tools.
        crate::fork::workflow_activation::on_first_input(
            server,
            &SessionId::new(prepared),
            first.text.as_deref(),
        )
        .await;
        let request = crate::worktree::ActivationRequest {
            prepared,
            expected_attempt: payload.expected_attempt_id.as_deref(),
            workspace: payload.workspace_id.as_deref(),
            requested: payload.execution_worktree.as_ref(),
            incognito,
        };
        return crate::worktree::activate(
            server,
            envelope,
            request,
            async |live| apply_draft_config(server, live, envelope, config, first).await,
            async |live| {
                // The reservation persisted the prepared session, so its admission has no draft to persist.
                submit_first(server, live, envelope, first, content)
                    .await
                    .ok()
                    .flatten()
            },
        )
        .await;
    }
    // B1.1: a session `cwd` is the managed-worktree shape, mapped onto the fork's direct execution-worktree route:
    // the worktree already exists (the Host ran `git worktree add` before sending; this agent never runs git), so
    // `cwd` is `executionWorktree {path, branchName: None}` — the session runs in the worktree while its row and
    // listing keep the workspace (`create_session_in_worktree`, `set_execution_worktree`). The fork's own
    // `executionWorktree` wins when both ride: it is the richer shape (it names a branch), and Node never combines
    // the two (its managed-worktree create carries no executionWorktree). Node does not tie
    // `worktreeCreation.path` to `cwd` (`workspaceRefWithCwd` reads only `cwd`; the record is stored as sent), so a
    // differing path is accepted and noted, not refused.
    let requested = payload.execution_worktree.clone().or_else(|| {
        payload.cwd.as_ref().map(|cwd| crate::worktree::Requested {
            path: cwd.clone(),
            branch_name: None,
        })
    });
    // Fork: the direct route refuses a dead worktree before the session exists.
    if let Some(requested) = &requested
        && let Err(ack) = crate::worktree::check_directory(server, envelope, requested, 0).await
    {
        return *ack;
    }
    let config = &payload.config;
    let first = payload.first_input.unwrap_or_default();
    // Refused before the session exists, so a malformed attachment leaves no session behind.
    let refs = match crate::attachments::parse_refs(&first.attachments) {
        Ok(refs) => refs,
        Err(error) => {
            return Ack::refused(
                &envelope.command_id,
                Status::Rejected,
                "proto.invalidPayload",
                error.message,
                0,
            );
        }
    };
    let chosen = selection(config.model_selection.as_ref())
        .or_else(|| selection(first.model_selection.as_ref()))
        .unwrap_or_else(|| server.defaults.selection.current());
    let defaults = ExecutionState {
        mode: server.defaults.mode,
        plan: false,
    };
    let ExecutionState {
        mode: permission,
        plan,
    } = resolve_execution(config.mode.as_deref(), config.plan_enabled, defaults)
        .unwrap_or(defaults);
    let id = payload
        .session_id
        .as_deref()
        .map_or_else(inbox::new_session_id, SessionId::new);
    // The first input's attachments are resolved before the session exists: text material that cannot be written
    // refuses the command and leaves no session behind.
    let content = match first_content(server, envelope, &id, &first, refs).await {
        Ok(content) => content,
        Err(ack) => return *ack,
    };
    // Fork: the existence check and the create run under the reservation gate, so a concurrent reservation or create
    // of the same id cannot slip between them.
    let gate = match server.reservations.acquire().await {
        Ok(permit) => permit,
        Err(reason) => {
            return Ack::refused(
                &envelope.command_id,
                Status::Failed,
                "fault.command.createSessionFailed",
                reason.to_owned(),
                0,
            );
        }
    };
    let failed = |reason: &str| {
        Ack::refused(
            &envelope.command_id,
            Status::Failed,
            "fault.command.createSessionFailed",
            reason.to_owned(),
            0,
        )
    };
    let existing =
        match crate::preparation::absent_if_not_found(server.kernel.session_snapshot(&id).await) {
            Ok(view) => view,
            // No error text: a storage error can name the storage path.
            Err(_) => return failed("reading the session failed"),
        };
    // Fork: the legacy create refuses every existing id, a live draft the store does not hold yet included.
    if existing_id == Existing::Refuse && (existing.is_some() || server.bridge.get(&id).is_some()) {
        return Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            "sessionId already exists".to_owned(),
            0,
        );
    }
    // Fork: a soft-deleted id is not free (Node refuses it before any write).
    if existing.is_none() {
        match crate::preparation::deleted(server, &id).await {
            Ok(false) => {}
            Ok(true) => {
                return Ack::refused(
                    &envelope.command_id,
                    Status::Rejected,
                    "proto.invalidPayload",
                    "sessionId already exists".to_owned(),
                    0,
                );
            }
            Err(reason) => return failed(reason),
        }
    }
    if let Some(view) = &existing {
        let marker = match crate::preparation::load(server, &id).await {
            Ok(marker) => marker,
            Err(reason) => return failed(reason),
        };
        let workspace_matches = payload
            .workspace_id
            .as_deref()
            .is_none_or(|workspace| view.meta.workspace.root == server.workspace(workspace).root);
        if let Err(reason) = crate::preparation::recreate_existing(
            marker.as_ref(),
            workspace_matches,
            crate::preparation::has_conversation(view),
            crate::preparation::ReserveIncognito {
                stored: view.meta.incognito,
                requested: incognito,
            },
        ) {
            tracing::warn!(
                event = "session.create_refused",
                reason,
                "createSession refused an existing session"
            );
            return Ack::refused(
                &envelope.command_id,
                Status::Rejected,
                "proto.invalidPayload",
                "sessionId already exists".to_owned(),
                0,
            );
        }
    }
    if let Some(followup) = config.followup_mode {
        server
            .followups
            .lock_unpoisoned()
            .insert(id.clone(), followup);
    }
    let workspace = payload.workspace_id.as_deref().unwrap_or_default();
    let request = CreateSession {
        id: Some(id.clone()),
        workspace: server.workspace(workspace),
        selection: chosen,
        mode: permission,
        plan,
        incognito,
    };
    // Fork: the direct route starts the session in its worktree (SessionStart included); the row keeps the
    // parent workspace, and opening it below picks up the stored worktree facts.
    let created = match &requested {
        Some(requested) => {
            server
                .kernel
                .create_session_in_worktree(
                    request,
                    rust_cli_kernel_api::env::EnvPath::new(&requested.path),
                    requested.branch_name.clone(),
                )
                .await
        }
        None => server.kernel.create_session(request).await,
    };
    drop(gate);
    let refused = |message: String| {
        Ack::refused(
            &envelope.command_id,
            Status::Failed,
            "fault.command.createSessionFailed",
            message,
            0,
        )
    };
    let id = match created {
        Ok(id) => id,
        Err(error) => return refused(error.to_string()),
    };
    // Fork: Node forwards `offPeakToolEnabled` on a v4 create only when it is `true` (`v4-bridge.ts`), and the runtime
    // gets its off-peak port then or when the workspace policy is on. The flag is recorded before the session opens.
    record_off_peak_flag(server, &id, payload.off_peak_tool_enabled);
    // Fork (W1, W7-1): the record takes its dynamic-workflow gate from the create parameters, then the Host's cached fact.
    record_workflow_gate(
        server,
        &id,
        payload.dynamic_workflow_enabled,
        payload.dynamic_workflow_mode,
    );
    // Fork (W7-11, 9.44, divergence 494): a `/workflow` first input activates the new session's tools.
    crate::fork::workflow_activation::on_first_input(server, &id, first.text.as_deref()).await;
    // B1.1: the creation fact is durable before the session opens on it, so the open below seeds the projection
    // with the marker like a cold restore does. Node persists its `worktree_creation` timeline part after the
    // first turn's session persistence and before TurnStarted (`turn.ts`); here the row's creation is that first
    // persistence and the first input below is the turn. Best effort like the activation's active receipt: the
    // session runs in its worktree regardless, and only the marker row would be missing after a restart.
    if let Some(creation) = &payload.worktree_creation
        && let Err(error) = crate::worktree::record_creation(server, &id, creation).await
    {
        tracing::warn!(
            event = "protocol.worktree.creation_record_failed",
            error = %error,
            "storing the worktree creation fact failed"
        );
    }
    let live = match server.live(&id).await {
        Ok(live) => live,
        Err(error) => return refused(error.to_string()),
    };
    crate::subscribe::announce(&live);
    let mut result = json!({"type": "createSession", "sessionId": id.as_str()});
    match submit_first(server, &live, envelope, &first, content).await {
        Ok(Some(input)) => result["input"] = input,
        Ok(None) => {}
        Err(ack) => return *ack,
    }
    Ack::accepted(&envelope.command_id, 0, Some(result))
}

/// Fork (W1, W7-1; specs/fork-rust-workflow-engine.md 9.2): records a session's dynamic-workflow gate from its create
/// parameters, then the Host's cached fact (Node `resolveDynamicWorkflowRuntimeGate`). Every route that creates, activates,
/// reserves or resumes a session calls it, so the record is rebuilt the way Node rebuilds it. Each caller records only
/// after its refusal points, so a refused command leaves the record as it was.
pub(crate) fn record_workflow_gate(
    server: &Server,
    id: &SessionId,
    enabled: Option<bool>,
    mode: Option<DynamicWorkflowMode>,
) {
    let gate = resolve_gate(enabled, mode, &server.dynamic_workflow_preferences());
    server.record_dynamic_workflow_gate(id, gate);
}

/// The content of a first input with attachments, resolved before any side effect of the command (the session's
/// creation or activation): text material that cannot be written refuses the command. `None` without text or refs.
async fn first_content(
    server: &Server,
    envelope: &Envelope,
    id: &SessionId,
    first: &Input,
    refs: Vec<crate::attachments::AttachmentRef>,
) -> Result<Option<Vec<ContentBlock>>, Box<Ack>> {
    match first.text.as_deref() {
        Some(text) if !refs.is_empty() => crate::attachments::content(server, id, text, refs)
            .await
            .map(Some)
            .map_err(|error| {
                Box::new(Ack::refused(
                    &envelope.command_id,
                    Status::Failed,
                    &error.message,
                    error.message.clone(),
                    0,
                ))
            }),
        _ => Ok(None),
    }
}

/// The first input of a new or activated session (createSession `firstInput`), queued behind SessionStart under the
/// createSession command id, with its attachments already resolved ([`first_content`]). The `input` field of the
/// result; `None` without text or when the session refused it; `Err` when the draft could not be persisted for it
/// ([`admit_input`]).
pub(crate) async fn submit_first(
    server: &Server,
    live: &rust_cli_protocol_core::sessions::Bridged<crate::live::Live>,
    envelope: &Envelope,
    first: &Input,
    content: Option<Vec<ContentBlock>>,
) -> Result<Option<Value>, Box<Ack>> {
    let Some(text) = first.text.clone() else {
        return Ok(None);
    };
    admit_input(server, live.handle.as_ref(), &text, &envelope.command_id, 0).await?;
    live.sink.remember_input(
        &envelope.command_id,
        input_meta(envelope, first, "startNow", "startNow"),
    );
    // The input's own mode, plan switch and model (Node `resolveSubmittedExecutionState`) apply when its turn starts,
    // as for `sendText`; missing parts are the session's current state.
    let view = live.handle.view().await.ok();
    let execution = input_execution(first, view.as_ref());
    let content = content.unwrap_or_default();
    // `firstInput` has no quotes.
    let intent = input_intent(
        envelope,
        first,
        QueuedKind::Text,
        None,
        ("startNow", "startNow"),
        live.sink.admit(),
    );
    let submit = Command::SubmitWith {
        intent: Some(Box::new(intent)),
        kind: QueuedKind::Text,
        text,
        content,
        delivery: Delivery::Queue,
        execution,
        behind_held: false,
        lease: None,
    };
    Ok(
        match send(live.handle.as_ref(), &envelope.command_id, submit).await {
            KernelAck::Accepted { .. } => {
                // Fork: the first input is a real user input; Node re-reads the trust banners for it too.
                crate::fork::workspace_trust::refresh_after_input(server, live.handle.id());
                Some(json!({"delivery": "startNow", "inputId": envelope.command_id}))
            }
            _ => None,
        },
    )
}

/// Fork: Node `admitInputCommand` persists a deferred session with the input's title before it accepts an input, so
/// the accepted input can no longer be dropped with its draft and a hook that blocks it does not leave "New session".
/// A deferred close that dropped the draft first refuses the input; any other failure fails the command like Node's
/// admission error (`fault.command.executionFailed`), before the input is remembered or sent. The text names no
/// storage detail. The title the admission wrote reaches the session actor before the input does, so the live views
/// show the stored title even when a `UserPromptSubmit` hook blocks the input (Node emits `SessionTitleUpdated` at the
/// persistence).
async fn admit_input(
    server: &Server,
    handle: &dyn SessionHandle,
    text: &str,
    command: &str,
    revision: u64,
) -> Result<(), Box<Ack>> {
    let session = handle.id();
    match server
        .kernel
        .queries()
        .persist_for_input(session, text)
        .await
    {
        Ok(admission) => {
            if let Some(title) = admission.title {
                send(
                    handle,
                    &format!("{command}#title"),
                    Command::AdoptTitle { title },
                )
                .await;
            }
            Ok(())
        }
        Err(error @ rust_cli_kernel_api::store::StoreError::NotFound { .. }) => {
            Err(Box::new(Ack::refused(
                command,
                Status::Rejected,
                "proto.sessionNotFound",
                error.to_string(),
                revision,
            )))
        }
        Err(error) => {
            tracing::warn!(event = "protocol.draft.persist_failed", session = %session.as_str(), error = %error, "persisting the draft for its input failed");
            Err(Box::new(Ack::refused(
                command,
                Status::Failed,
                "fault.command.executionFailed",
                "persisting the session for its input failed".to_owned(),
                revision,
            )))
        }
    }
}

/// Fork: reservation. Creates the session with the draft's selection and stores a preparing marker; a repeat with
/// the same submission returns the same session, anything else that already owns the id is refused.
async fn reserve_submission(
    server: &Server,
    envelope: &Envelope,
    (payload, incognito): (&CreateSessionPayload, Option<IncognitoProfile>),
    submission: &str,
) -> Ack {
    let refused = |code: &str, message: String| {
        Ack::refused(&envelope.command_id, Status::Rejected, code, message, 0)
    };
    let id = SessionId::new(payload.session_id.as_deref().unwrap_or(submission));
    let accepted = |id: &SessionId| {
        Ack::accepted(
            &envelope.command_id,
            0,
            Some(json!({"type": "createSession", "sessionId": id.as_str()})),
        )
    };
    // Held from the existence check to the marker save (see ReservationGate); released before the session is opened.
    let reservation = match server.reservations.acquire().await {
        Ok(permit) => permit,
        Err(reason) => {
            return Ack::refused(
                &envelope.command_id,
                Status::Failed,
                "fault.command.createSessionFailed",
                reason.to_owned(),
                0,
            );
        }
    };
    // Only "no such session" leaves the id free; any other snapshot error stops the reservation.
    let existing =
        match crate::preparation::absent_if_not_found(server.kernel.session_snapshot(&id).await) {
            Ok(view) => view,
            Err(_) => {
                // No error text: a storage error can name the storage path.
                return Ack::refused(
                    &envelope.command_id,
                    Status::Failed,
                    "fault.command.createSessionFailed",
                    "reading the session failed".to_owned(),
                    0,
                );
            }
        };
    // Fork: a soft-deleted id is not free (Node refuses it before any write).
    if existing.is_none() {
        match crate::preparation::deleted(server, &id).await {
            Ok(false) => {}
            Ok(true) => {
                return refused(
                    "proto.invalidPayload",
                    format!("session {} cannot be reserved: it was deleted", id.as_str()),
                );
            }
            Err(reason) => {
                return Ack::refused(
                    &envelope.command_id,
                    Status::Failed,
                    "fault.command.createSessionFailed",
                    reason.to_owned(),
                    0,
                );
            }
        }
    }
    if let Some(view) = &existing {
        let marker = match crate::preparation::load(server, &id).await {
            Ok(marker) => marker,
            Err(reason) => {
                return Ack::refused(
                    &envelope.command_id,
                    Status::Failed,
                    "fault.command.createSessionFailed",
                    reason.to_owned(),
                    0,
                );
            }
        };
        let workspace_matches = payload
            .workspace_id
            .as_deref()
            .is_none_or(|workspace| view.meta.workspace.root == server.workspace(workspace).root);
        match crate::preparation::reserve_existing(
            marker.as_ref(),
            submission,
            workspace_matches,
            crate::preparation::has_conversation(view),
            crate::preparation::ReserveIncognito {
                stored: view.meta.incognito,
                requested: incognito,
            },
        ) {
            crate::preparation::Reserve::Repeat => return accepted(&id),
            crate::preparation::Reserve::Adopt => {}
            crate::preparation::Reserve::Refuse(reason) => {
                tracing::warn!(
                    event = "session.reserve_refused",
                    reason,
                    "a submission could not reserve an existing session"
                );
                return refused(
                    "proto.invalidPayload",
                    format!("session {} cannot be reserved: {reason}", id.as_str()),
                );
            }
        }
    }
    let workspace = payload.workspace_id.as_deref().unwrap_or_default();
    let created = if existing.is_some() {
        Ok(id.clone())
    } else {
        server
            .kernel
            .create_session(CreateSession {
                id: Some(id.clone()),
                workspace: server.workspace(workspace),
                selection: selection(payload.config.model_selection.as_ref())
                    .unwrap_or_else(|| server.defaults.selection.current()),
                mode: server.defaults.mode,
                plan: false,
                incognito,
            })
            .await
    };
    let id = match created {
        Ok(id) => id,
        Err(error) => {
            return Ack::refused(
                &envelope.command_id,
                Status::Failed,
                "fault.command.createSessionFailed",
                error.to_string(),
                0,
            );
        }
    };
    // Fork (W7-1, spec 9.2): recorded once the session exists, so a failed create leaves no record behind.
    record_workflow_gate(
        server,
        &id,
        payload.dynamic_workflow_enabled,
        payload.dynamic_workflow_mode,
    );
    let marker = crate::preparation::Marker::preparing(submission, server.context.now());
    // No error text: a storage error can name the storage path.
    if crate::preparation::save(server, &id, &marker)
        .await
        .is_err()
    {
        return Ack::refused(
            &envelope.command_id,
            Status::Failed,
            "fault.command.createSessionFailed",
            "storing the submission reservation failed".to_owned(),
            0,
        );
    }
    drop(reservation);
    match server.live(&id).await {
        Ok(live) => {
            live.sink.set_preparation(marker.exposed());
            crate::subscribe::announce(&live);
        }
        Err(error) => {
            tracing::warn!(event = "protocol.preparation.open_failed", error = %error, "opening the reserved session failed");
        }
    }
    accepted(&id)
}

/// Fork: activation. Reports how far an earlier attempt got so the client neither re-sends an admitted first
/// input nor skips one that never arrived. The marker stays preparing until the first sendText is admitted.
async fn activate_submission(
    server: &Server,
    envelope: &Envelope,
    (payload, incognito): (&CreateSessionPayload, Option<IncognitoProfile>),
    prepared: &str,
    expected: &str,
) -> Ack {
    // Node `v4-bridge.ts`: a submission activation names no worktree; a worktree is never silently dropped.
    if payload.execution_worktree.is_some() || payload.expected_attempt_id.is_some() {
        return Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            "Prepared submission does not match the requested workspace or submission",
            0,
        );
    }
    let id = SessionId::new(prepared);
    // Node compares the reservation's workspace with `workspaceId`: an activation from another workspace is refused.
    let listed = crate::worktree::listed_key(server, &id).await;
    let workspace_matches = payload.workspace_id.is_some() && payload.workspace_id == listed;
    if !workspace_matches {
        return Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            "Prepared submission does not match the requested workspace or submission",
            0,
        );
    }
    let marker = match crate::preparation::load(server, &id).await {
        Ok(Some(marker)) if marker.submission_id == expected => marker,
        _ => {
            return Ack::refused(
                &envelope.command_id,
                Status::Rejected,
                "proto.invalidPayload",
                format!("session {prepared} has no reservation for submission {expected}"),
                0,
            );
        }
    };
    let live = match server.live(&id).await {
        Ok(live) => live,
        Err(error) => {
            return Ack::refused(
                &envelope.command_id,
                Status::Failed,
                "fault.command.createSessionFailed",
                kernel_error(&error).message,
                0,
            );
        }
    };
    // Fork: the reservation froze the profile on the row; the activation must ask for the same one (absent is not
    // equal to present), as Node's bridge checks `incognitoProfilesEqual`.
    if live.sink.incognito() != incognito {
        return Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            "Prepared submission does not match the frozen incognito profile".to_owned(),
            0,
        );
    }
    // Fork (W7-1, spec 9.2): past every refusal above (the workspace, the reservation, the frozen profile).
    record_workflow_gate(
        server,
        &id,
        payload.dynamic_workflow_enabled,
        payload.dynamic_workflow_mode,
    );
    let admitted = match payload.expected_first_input_command_id.as_deref() {
        Some(first) => server
            .kernel
            .queries()
            .records(&id, inbox::COMMAND_FACT)
            .await
            .ok()
            .and_then(|records| inbox::find_fact(&records, first))
            .is_some_and(|ack| ack.status == Status::Accepted),
        None => false,
    };
    let outcome = if admitted {
        "input-admitted"
    } else if marker.active {
        "already-active"
    } else {
        // The draft's choices: the first sendText carries them too, this keeps a config-only activation right.
        // A refused guarded mode fails the activation (Node rethrows it); the reservation stays for a retry.
        if let Err(message) =
            apply_draft_config(server, &live, envelope, &payload.config, &Input::default()).await
        {
            return Ack::refused(
                &envelope.command_id,
                Status::Failed,
                "fault.command.executionFailed",
                message,
                0,
            );
        }
        "input-pending"
    };
    Ack::accepted(
        &envelope.command_id,
        0,
        Some(
            json!({"type": "createSession", "sessionId": id.as_str(), "preparedActivation": outcome}),
        ),
    )
}

/// Fork: a prepared session takes the draft's model, mode, plan switch and follow-up mode (Node
/// `applyRequestedSessionConfig`). Without a model in the config the first input's model is the session's, as an
/// ordinary createSession chooses it, so SessionStart and later turns run on it (in Node the first turn's model
/// becomes the session's when it starts, and SessionStart runs in that turn).
///
/// A refused step is logged and the session keeps its settings, except when the config or the first input asks for
/// `guarded`: Node rethrows that failure (`session-mgmt.ts` `runActivation`), since running with the previous, possibly
/// broader, permission mode is not an option. The `Err` carries the refusal.
///
/// The steps run inside the session's switch turn ([`crate::live::Live::config_switch`]), as Node runs
/// `applyRequestedSessionConfig` inside `runSessionModelConfigMutation`: a concurrent switch is applied after them.
pub(crate) async fn apply_draft_config(
    server: &Server,
    live: &rust_cli_protocol_core::sessions::Bridged<crate::live::Live>,
    envelope: &Envelope,
    config: &SessionConfig,
    first: &Input,
) -> Result<(), String> {
    let handle = live.handle.as_ref();
    let _turn = live.sink.config_switch().await.map_err(str::to_owned)?;
    let mut refusals = Vec::new();
    if let Some(chosen) = selection(config.model_selection.as_ref())
        .or_else(|| selection(first.model_selection.as_ref()))
    {
        refusals.push(
            send(
                handle,
                &format!("{}:model", envelope.command_id),
                Command::SetModel { selection: chosen },
            )
            .await,
        );
    }
    let current = handle
        .view()
        .await
        .ok()
        .map_or_else(ExecutionState::default, |view| ExecutionState {
            mode: view.mode,
            plan: view.plan,
        });
    if let Some(ExecutionState {
        mode: permission,
        plan,
    }) = resolve_execution(config.mode.as_deref(), config.plan_enabled, current)
    {
        refusals.push(
            send(
                handle,
                &format!("{}:mode", envelope.command_id),
                Command::SetMode { mode: permission },
            )
            .await,
        );
        refusals.push(
            send(
                handle,
                &format!("{}:plan", envelope.command_id),
                Command::SetPlan { enabled: plan },
            )
            .await,
        );
    }
    let refused = refusals.into_iter().find_map(|ack| match ack {
        KernelAck::Rejected { reason } => Some(reason),
        KernelAck::Accepted { .. } | KernelAck::Duplicate => None,
    });
    if let Some(reason) = refused {
        let guarded = [config.mode.as_deref(), first.mode.as_deref()].contains(&Some("guarded"));
        if guarded {
            return Err(reason);
        }
        tracing::warn!(
            event = "protocol.create.config_failed",
            "the draft config was refused; the session keeps its settings"
        );
    }
    // Node writes only a non-default follow-up mode; the open session's projection and a later cold open both take it.
    if let Some(followup) = config.followup_mode.filter(|mode| *mode != Followup::Queue) {
        server
            .followups
            .lock_unpoisoned()
            .insert(handle.id().clone(), followup);
        let sink = live.sink.clone();
        live.run(Box::pin(async move { sink.set_followup(followup).await }));
    }
    Ok(())
}

/// Fork: worktree preparation (Node `createSession` with `worktreePreparation`): only the workspace and the
/// worktree request; runtime settings and input belong to the activation.
async fn prepare_worktree(
    server: &Server,
    envelope: &Envelope,
    payload: &CreateSessionPayload,
    request: &crate::worktree::Request,
) -> Ack {
    let refused = |message: &str| {
        Ack::refused(
            &envelope.command_id,
            Status::Rejected,
            "proto.invalidPayload",
            message,
            0,
        )
    };
    let raw = &envelope.payload;
    if payload.prepared_session_id.is_some()
        || payload.first_input.is_some()
        || payload.execution_worktree.is_some()
        || !raw["config"].is_null()
        || !raw["permissionScope"].is_null()
    {
        return refused("worktree preparation cannot include runtime or input settings");
    }
    if !raw["incognito"].is_null() {
        return refused(
            "worktree preparation cannot include an incognito profile; send it on the activation createSession",
        );
    }
    let workspace = payload.workspace_id.as_deref().unwrap_or_default();
    crate::worktree::prepare(
        server,
        envelope,
        workspace,
        request,
        server.defaults.selection.current(),
    )
    .await
}

/// Fork: the first input of a reserved session was admitted: persist the marker as active, then drop
/// `submissionPreparation` from the snapshot and the sessions-index row (after the events already received).
async fn complete_first_submission(
    server: &Server,
    live: &std::sync::Arc<rust_cli_protocol_core::sessions::Bridged<crate::live::Live>>,
    envelope: &Envelope,
) {
    let Some(session) = envelope.session_id.as_deref() else {
        return;
    };
    let id = SessionId::new(session);
    let Ok(Some(marker)) = crate::preparation::load(server, &id).await else {
        return;
    };
    if marker.active {
        return;
    }
    // An older renderer omits firstSubmissionId: complete any still-preparing reservation, as Node does.
    if let Some(submission) = envelope.payload["firstSubmissionId"].as_str()
        && submission != marker.submission_id
    {
        return;
    }
    if crate::preparation::save(server, &id, &marker.activated(server.context.now()))
        .await
        .is_err()
    {
        // No error text: a storage error can name the storage path.
        tracing::warn!(
            event = "protocol.preparation.complete_failed",
            "storing the active submission marker failed"
        );
    }
    let sink = live.sink.clone();
    live.run(Box::pin(async move { sink.complete_preparation().await }));
}

fn input_meta(
    envelope: &Envelope,
    input: &Input,
    requested: &'static str,
    admitted: &'static str,
) -> InputMeta {
    InputMeta {
        client: envelope.client_id.clone(),
        origin: envelope
            .input_origin
            .clone()
            .or_else(|| input.input_origin.clone()),
        text: input.text.clone().unwrap_or_default(),
        admitted_at: 0,
        requested,
        admitted,
        attachments: input.attachments.clone(),
        automation: TurnLimits::new(input.automation_id.as_deref(), Vec::new())
            .automation()
            .map(str::to_owned),
    }
}

/// Fork: Node `inputIntentMetadata` (`bootstrap/src/zcode-protocol-v4/commands/input-intent.ts`): the admitted
/// facts of one App input, in Node's key order (specs/fork-agent-runtime-selection.md, Conversation quotes in Rust
/// mode). `admission` is the input's `admissionSeq` and `admittedAt`.
fn input_intent(
    envelope: &Envelope,
    input: &Input,
    kind: QueuedKind,
    quotes: Option<&[rust_cli_kernel_api::conversation_quote::Quote]>,
    (requested, admitted): (&str, &str),
    (seq, at): (u64, u64),
) -> rust_cli_kernel_api::input_intent::InputIntent {
    let mut fields = serde_json::Map::new();
    let origin = envelope
        .input_origin
        .as_deref()
        .or(input.input_origin.as_deref())
        .filter(|origin| matches!(*origin, "desktop" | "mobile"));
    if let Some(origin) = origin {
        fields.insert("inputOrigin".into(), json!(origin));
    }
    if let Some(quotes) = quotes {
        fields.insert(
            rust_cli_kernel_api::input_intent::QUOTES.into(),
            json!(quotes),
        );
    }
    if let Some(source) = input.bot_group_source.as_ref().filter(|v| !v.is_null()) {
        fields.insert(
            rust_cli_kernel_api::input_intent::BOT_GROUP_SOURCE.into(),
            source.clone(),
        );
    }
    // Gen UI widget state travels with the input (queue, guide, retry, cold restore), as Node's canonical intent.
    if let Some(context) = input.gen_ui_context.as_ref() {
        fields.insert(
            rust_cli_kernel_api::input_intent::GEN_UI_CONTEXT.into(),
            context.clone(),
        );
    }
    let command = envelope.command_id.as_str();
    fields.insert("sourceCommandId".into(), json!(command));
    fields.insert("queueItemId".into(), json!(format!("queue_{command}")));
    let client = Some(envelope.client_id.as_str()).filter(|client| !client.is_empty());
    fields.insert("clientId".into(), json!(client.unwrap_or("cli")));
    let kind = if kind == QueuedKind::Goal {
        "sendGoalCommand"
    } else {
        "sendText"
    };
    fields.insert("kind".into(), json!(kind));
    fields.insert(
        rust_cli_kernel_api::input_intent::TEXT.into(),
        json!(input.text.as_deref().unwrap_or_default()),
    );
    if let Some(selection) = input.model_selection.as_ref().filter(|v| !v.is_null()) {
        fields.insert("modelSelection".into(), selection.clone());
    }
    if let Some(mode) = input.mode.as_deref().filter(|mode| !mode.is_empty()) {
        fields.insert("mode".into(), json!(mode));
    }
    if let Some(plan) = input.plan_enabled {
        fields.insert("planEnabled".into(), json!(plan));
    }
    fields.insert("admissionSeq".into(), json!(seq));
    fields.insert("admittedAt".into(), json!(at));
    fields.insert("requestedDelivery".into(), json!(requested));
    fields.insert("admittedDelivery".into(), json!(admitted));
    if !input.attachments.is_empty() {
        fields.insert("attachmentRefs".into(), json!(input.attachments));
    }
    // Node `inputIntentMetadata`: the shared context refs follow the Gen UI state, as sent (`[]` stays).
    if let Some(refs) = input.context_refs.as_ref() {
        fields.insert("sharedContextRefs".into(), json!(refs));
    }
    // B4: Node `inputIntentMetadata` puts `source` last and only when the command carries one; zod rebuilds it in
    // the schema's key order, so the stored object does too.
    if let Some(source) = input.source.as_ref().filter(|source| !source.is_null()) {
        fields.insert(
            rust_cli_kernel_api::input_intent::SOURCE.into(),
            source_in_schema_order(source),
        );
    }
    rust_cli_kernel_api::input_intent::InputIntent::from_fields(fields)
}

/// B4: the source's keys in `conversationInputSourceSchema` order (`input-intent.ts`). The inbound schema has already
/// refused unknown keys, so only the schema's own fields are copied, in its order. An unknown kind is returned as is.
fn source_in_schema_order(source: &Value) -> Value {
    let fields: &[&str] = match source.get("kind").and_then(Value::as_str) {
        Some("pluginUi") => &["kind", "pluginId", "toolCallId"],
        Some("session") => &["kind", "sessionId", "title"],
        Some("genUi") => &["kind", "path", "title"],
        Some("extension") => &["kind", "pluginId"],
        _ => return source.clone(),
    };
    let mut ordered = serde_json::Map::new();
    for key in fields {
        if let Some(value) = source.get(*key) {
            ordered.insert((*key).to_owned(), value.clone());
        }
    }
    Value::Object(ordered)
}

/// Fork (slice 3 layer B): an input carrying `modelExecution.offPeak` is admitted as a pending off-peak run. Its run
/// opens when its turn starts (Node `prepareOffPeakTurn`), so a refused or dropped input opens nothing.
fn admit_off_peak_run(
    server: &Server,
    session: &str,
    input: &Input,
    command: &str,
    revision: u64,
) -> Result<(), Box<Ack>> {
    let Some(run) = input
        .model_execution
        .as_ref()
        .and_then(|execution| execution.off_peak.as_ref())
    else {
        return Ok(());
    };
    let identity_missing = || {
        Box::new(Ack::refused(
            command,
            Status::Failed,
            "off_peak_execution_identity_missing",
            "off_peak_execution_identity_missing",
            revision,
        ))
    };
    // Node `prepareOffPeakTurn` needs both: the model the run uses and the task it runs for.
    let chosen = selection(input.model_selection.as_ref());
    let provider = chosen.as_ref().map(|chosen| chosen.provider.clone());
    let task = input
        .off_peak_task_id
        .as_deref()
        .filter(|id| !id.trim().is_empty());
    let (Some(provider), Some(task)) = (provider, task) else {
        return Err(identity_missing());
    };
    // The execution id is trimmed as the turn's limits trim it (`TurnLimits::with_off_peak_run`): a blank one names no
    // run, so the run's id and its turns' id cannot disagree.
    let execution = run.execution_id.trim();
    if execution.is_empty() {
        return Err(identity_missing());
    }
    let pending = crate::off_peak_control::PendingRun {
        session: session.to_owned(),
        execution_id: execution.to_owned(),
        off_peak_task_id: task.to_owned(),
        ticket_id: run.ticket_id.clone(),
        provider_id: provider,
        provider_error_code: run.provider_error_code.clone(),
        selection: chosen,
        request_auth: input
            .model_execution
            .as_ref()
            .and_then(|execution| execution.request_auth.as_ref())
            .and_then(crate::off_peak_control::supplied_auth),
    };
    server
        .context
        .off_peak
        .admit(session, command, pending)
        .map_err(|_| {
            Box::new(Ack::refused(
                command,
                Status::Failed,
                "off_peak_execution_already_active",
                "off_peak_execution_already_active",
                revision,
            ))
        })
}

/// Fork (slice 3 layer B, Node `acceptOffPeakUserTakeover`): an input that brings its own model selection takes the
/// session's open off-peak run over, and the Host is told. The run's own input carries `modelExecution.offPeak` and
/// never takes its own run over.
async fn take_over_off_peak_run(server: &Server, session: &str, input: &Input) {
    let is_run_input = input
        .model_execution
        .as_ref()
        .is_some_and(|execution| execution.off_peak.is_some());
    let Some(chosen) = selection(input.model_selection.as_ref()).filter(|_| !is_run_input) else {
        return;
    };
    for note in server.context.off_peak.take_over(session, chosen) {
        server
            .context
            .peer
            .notify(crate::off_peak_control::LIFECYCLE, &note)
            .await;
    }
}

/// Fork: Node's `applyHeldQueueDisposition`. After a finished turn a paused queue (`autoDrain` off, items
/// waiting) routes input as `choice`: without a disposition the input is refused
/// (`heldQueueDispositionRequired`), a queue that changed since the client's confirmation is stale
/// (`guard.heldQueueConfirmationStale`), `clearQueueAndSend` drops the waiting items and releases the hold, and
/// `keepQueueAndSend` leaves them. The input itself then starts at once: an idle submit is not held.
async fn held_queue_choice(
    handle: &dyn SessionHandle,
    live: &crate::live::Live,
    envelope: &Envelope,
    input: &Input,
    view: Option<&rust_cli_kernel_api::session_api::SessionView>,
    phase: Phase,
    revision: u64,
) -> Result<(), Box<Ack>> {
    let command = envelope.command_id.as_str();
    let queue = view.map(|view| view.queue.as_slice()).unwrap_or_default();
    let completed = matches!(phase, Phase::CompletedSuccess | Phase::CompletedInterrupted);
    if !(completed && !queue.is_empty() && !live.auto_drain()) {
        return Ok(());
    }
    let refused = |code: &str, message: &str| {
        Box::new(Ack::refused(
            command,
            Status::Rejected,
            code,
            message.to_owned(),
            revision,
        ))
    };
    let Some(disposition) = input.held_queue_disposition else {
        return Err(refused(
            "heldQueueDispositionRequired",
            "held queue requires heldQueueDisposition (clearQueueAndSend | keepQueueAndSend)",
        ));
    };
    if let Some(expected) = &input.expected_held_queue_item_ids {
        let current: std::collections::HashSet<String> = queue
            .iter()
            .map(|item| format!("queue_{}", item.command.as_str()))
            .collect();
        let confirmed: std::collections::HashSet<&String> = expected.iter().collect();
        let same = confirmed.len() == expected.len()
            && current.len() == expected.len()
            && expected.iter().all(|id| current.contains(id));
        if !same {
            return Err(refused(
                "guard.heldQueueConfirmationStale",
                "paused queue changed after send confirmation opened",
            ));
        }
    }
    if disposition == HeldDisposition::ClearQueueAndSend {
        for item in queue {
            send(
                handle,
                &format!("{command}:clear:{}", item.command.as_str()),
                Command::ClearQueued {
                    command: item.command.clone(),
                },
            )
            .await;
        }
        // The Stop's hold protected the cleared items only (Node ISSUE-063): release it after the clear.
        let release = send(
            handle,
            &format!("{command}:release"),
            Command::HoldQueue { held: false },
        )
        .await;
        if matches!(release, KernelAck::Accepted { .. }) {
            live.set_auto_drain(true).await;
        }
    }
    Ok(())
}

/// Fork: the execution state an input was submitted with (Node's Submission), frozen on the kernel's
/// queued item when it waits; missing parts are the session's current state.
fn input_execution(
    input: &Input,
    view: Option<&rust_cli_kernel_api::session_api::SessionView>,
) -> Option<InputExecution> {
    let chosen = selection(input.model_selection.as_ref());
    let current = view.map_or_else(ExecutionState::default, |view| ExecutionState {
        mode: view.mode,
        plan: view.plan,
    });
    // Each field overrides the session's own (Node `resolveExecutionState(payload, current)`): a plan switch without a
    // mode keeps the session's mode, and the legacy `mode: "plan"` keeps it too.
    let resolved = resolve_execution(input.mode.as_deref(), input.plan_enabled, current);
    // Fork: an off-peak run's turn never queues more off-peak work (Node `OFF_PEAK_EXECUTION_TOOL_DENYLIST`).
    let mut hidden = input.tool_disallowlist.clone();
    if input
        .off_peak_task_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        hidden.push(rust_cli_kernel_api::tool_names::OFF_PEAK_CREATE.to_owned());
    }
    // Fork (slice 3 layer B): the turn's model requests are sent on the off-peak run's ticket.
    let off_peak = input
        .model_execution
        .as_ref()
        .and_then(|execution| execution.off_peak.as_ref())
        .map(|run| run.execution_id.as_str());
    let limits = TurnLimits::new(input.automation_id.as_deref(), hidden)
        .with_off_peak_run(off_peak, chosen.clone());
    if chosen.is_none() && resolved.is_none() && limits.is_empty() {
        return None;
    }
    // Fork: limits alone name no state (Node gives none): the session's is recorded, never applied, so a missing view
    // or a mode switched while the input waits is not overwritten.
    let keeps_session_state = chosen.is_none() && resolved.is_none();
    let state = resolved.unwrap_or(current);
    Some(InputExecution {
        state,
        selection: chosen,
        limits,
        keeps_session_state,
    })
}

/// How a `sendText` input is admitted. Running, it is steered into the turn (`guide`) or queued; idle, it starts now.
/// Fork: content blocks (attachments) are never steered into a running turn; they wait for it to end. Node steers
/// only into an active turn (`prompt-admission.ts` `canSteer`): while the session runs a job without one (the goal
/// completion verifier), a guide is a future queue item, shown in the queue rather than as a pending guide row.
fn admission(
    requested: Option<Requested>,
    followup: Followup,
    phase: Phase,
    turn_running: bool,
    unsteerable_input: bool,
) -> (Delivery, &'static str) {
    let running = phase == Phase::Running;
    let steerable = running && turn_running && !unsteerable_input;
    match (requested, running) {
        (Some(Requested::Guide), true) if steerable => (Delivery::Steer, "guide"),
        (None, true) if steerable && followup == Followup::Guide => (Delivery::Steer, "guide"),
        (_, true) => (Delivery::Queue, "queue"),
        (_, false) => (Delivery::Queue, "startNow"),
    }
}

/// Fork: the `sendText` ACK's `delivery` from the kernel's real admission (Node `session-flow.ts` answers from
/// `started.admission.kind`): a started input is `startNow`, a queued one `queue`, a queued guide stays `guide` (it
/// steers into the running turn). The projection's prediction loses in both races (a turn that ended before the
/// submit, a turn or lease that appeared). A refusal or duplicate keeps the prediction.
fn acked_delivery(
    predicted: &'static str,
    kernel: &rust_cli_kernel_api::session_api::Ack,
) -> &'static str {
    use rust_cli_kernel_api::session_api::{Ack as KernelAck, CommandResult};
    match kernel {
        KernelAck::Accepted {
            result: CommandResult::Queued,
        } if predicted == "startNow" => "queue",
        KernelAck::Accepted {
            result: CommandResult::Queued,
        } => predicted,
        KernelAck::Accepted { .. } => "startNow",
        KernelAck::Rejected { .. } | KernelAck::Duplicate => predicted,
    }
}

/// Fork: an input that cannot be steered into a running turn: content blocks (attachments) wait for the turn to end,
/// and turn limits (an automation run's id and hidden tools) belong to a turn of the input's own, which a steered input
/// would not have.
fn unsteerable(with_attachments: bool, execution: Option<&InputExecution>) -> bool {
    with_attachments || execution.is_some_and(|execution| !execution.limits.is_empty())
}

/// Fork: Node `resolveTurnOffPeakTaskId`. The explicit id wins. A resumed dispatch carries only its input id, of the
/// form `offpeak-<id>[:resume:<id>]`, so that id (up to the first colon) names the task.
fn resolve_off_peak_task_id(explicit: Option<&str>, input_id: &str) -> Option<String> {
    const PREFIX: &str = "offpeak-";
    if let Some(id) = explicit.map(str::trim).filter(|id| !id.is_empty()) {
        return Some(id.to_owned());
    }
    let input_id = input_id.trim();
    if !input_id.starts_with(PREFIX) {
        return None;
    }
    let task = input_id.split(':').next().unwrap_or(input_id);
    (task.len() > PREFIX.len()).then(|| task.to_owned())
}

/// Fork: `sendText` with `requestedDelivery: "startNow"` (the composer's modifier-key send in queue mode).
fn requests_start_now(envelope: &Envelope) -> bool {
    envelope
        .payload
        .get("requestedDelivery")
        .and_then(Value::as_str)
        == Some("startNow")
}

/// Fork: Node `session-flow.ts` `forceStartNow`: a `startNow` input while a turn (or the goal verifier) runs preempts
/// it and starts at once instead of being queued. Same steps as `sendQueuedNow`: reserve the foreground (the promotion
/// lease, so the drain after the stopped turn cannot start a queued item or a background notice first), interrupt and
/// wait for the turn to finish, submit the input to the idle session, then release the reservation.
async fn send_text_now(
    server: &Server,
    live: &rust_cli_protocol_core::sessions::Bridged<crate::live::Live>,
    envelope: &Envelope,
    phase: Phase,
    revision: u64,
) -> Ack {
    let handle = live.handle.as_ref();
    let part = |suffix: &str| format!("{}:{suffix}", envelope.command_id);
    // Node `send-now:<commandId>`: the lease's owner. Another promotion owning the foreground refuses the input as
    // Node does (`send now foreground promotion is busy`), and that lease is left alone. Node throws
    // `V4InputAdmissionRejectedError` and the gateway answers a thrown command error with `status: "failed"`.
    let lease = format!("send-now:{}", envelope.command_id);
    if let rust_cli_kernel_api::session_api::Ack::Rejected { .. } = send(
        handle,
        &part("reserve"),
        Command::ReserveForeground {
            reserved: true,
            lease: lease.clone(),
        },
    )
    .await
    {
        return Ack::refused(
            &envelope.command_id,
            Status::Failed,
            "fault.command.inputRejected",
            "send now foreground promotion is busy",
            revision,
        );
    }
    let ack = match crate::fork::settle_running_turn(live, envelope).await {
        Ok(()) => {
            send_text(
                server,
                live,
                envelope,
                QueuedKind::Text,
                phase,
                revision,
                Some(&lease),
            )
            .await
        }
        // A failed preemption is a thrown error in Node too (`preemptActiveTurnAndWait`): `failed`.
        Err(reason) => Ack::refused(
            &envelope.command_id,
            Status::Failed,
            "fault.command.inputRejected",
            reason,
            revision,
        ),
    };
    send(
        handle,
        &part("release"),
        Command::ReserveForeground {
            reserved: false,
            lease: format!("send-now:{}", envelope.command_id),
        },
    )
    .await;
    ack
}

/// B4: Node's `sendGoalCommand` schema has no `source` (zod strips it); only `sendText` and `firstInput` carry one.
/// The goal's intent therefore never has a source, and its card shows no extension origin.
fn without_goal_source(kind: QueuedKind, mut input: Input) -> Input {
    if kind == QueuedKind::Goal {
        input.source = None;
    }
    input
}

/// `sendText` and (fork) `sendGoalCommand`: one admission path; the kernel decides between starting
/// now and queueing, and applies the input's execution state only when its turn starts
/// (`Command::SubmitWith`), so a queued input never changes the running turn's mode or model.
#[allow(
    clippy::too_many_arguments,
    reason = "the sendText admission inputs plus the promotion lease"
)]
async fn send_text(
    server: &Server,
    bridged: &rust_cli_protocol_core::sessions::Bridged<crate::live::Live>,
    envelope: &Envelope,
    kind: QueuedKind,
    phase: Phase,
    revision: u64,
    promotion: Option<&str>,
) -> Ack {
    let handle = bridged.handle.as_ref();
    let live = bridged.sink.as_ref();
    let mut input: Input = match payload(envelope) {
        Ok(input) => without_goal_source(kind, input),
        Err(ack) => return *ack,
    };
    let command = envelope.command_id.as_str();
    input.off_peak_task_id = resolve_off_peak_task_id(input.off_peak_task_id.as_deref(), command);
    let input = {
        let mut input = input;
        if let Err(reason) = normalize_context_refs(&mut input) {
            return Ack::refused(
                command,
                Status::Rejected,
                "proto.invalidPayload",
                reason,
                revision,
            );
        }
        input
    };
    // Fork: Node's `guard.planGoalMutuallyExclusive` (plan cannot create a goal).
    if kind == QueuedKind::Goal && input.plan_enabled == Some(true) {
        return Ack::refused(
            command,
            Status::Rejected,
            "guard.planGoalMutuallyExclusive",
            "plan mode cannot set a goal",
            revision,
        );
    }
    if let Err(reason) = rust_cli_kernel_api::conversation_quote::validate(
        input.conversation_quotes.as_deref().unwrap_or_default(),
    ) {
        return Ack::refused(
            command,
            Status::Rejected,
            "proto.invalidPayload",
            reason,
            revision,
        );
    }
    // Attachments, slash expansion and the prompt hook see the typed text; the session adds the quote block from the
    // input intent (Node composes `expandedInput`).
    let typed = input.text.clone().unwrap_or_default();
    // Checked before any side effect (model or mode change), so a refused input changes nothing.
    let refs = match crate::attachments::parse_refs(&input.attachments) {
        Ok(refs) => refs,
        Err(error) => {
            return Ack::refused(
                command,
                Status::Rejected,
                "proto.invalidPayload",
                error.message,
                revision,
            );
        }
    };
    // Resolved before any side effect (held queue, remembered input): text material that cannot be written refuses the
    // input and changes nothing.
    let content = if refs.is_empty() {
        Vec::new()
    } else {
        match crate::attachments::content(server, handle.id(), &typed, refs).await {
            Ok(content) => content,
            Err(error) => {
                return Ack::refused(
                    command,
                    Status::Failed,
                    &error.message,
                    error.message.clone(),
                    revision,
                );
            }
        }
    };
    let view = handle.view().await.ok();
    // Fork: checked before the model or mode change, like Node's admission.
    if let Err(ack) = held_queue_choice(
        handle,
        live,
        envelope,
        &input,
        view.as_ref(),
        phase,
        revision,
    )
    .await
    {
        return *ack;
    }
    // Fork (slice 3 layer B): an off-peak input opens its run before it is admitted.
    if let Err(ack) = admit_off_peak_run(
        server,
        handle.id().as_str(),
        &input,
        envelope.command_id.as_str(),
        revision,
    ) {
        return *ack;
    }
    let execution = input_execution(&input, view.as_ref());
    let requested = input.requested_delivery;
    // A preempted turn has settled: the input starts now even though the snapshot still said running.
    let admission_phase = if promotion.is_some() {
        Phase::CompletedInterrupted
    } else {
        phase
    };
    let (delivery, admitted) = admission(
        requested,
        live.followup(),
        admission_phase,
        view.as_ref().is_none_or(|view| view.running),
        unsteerable(!content.is_empty(), execution.as_ref()),
    );
    let text = input.text.clone().unwrap_or_default();
    if let Err(ack) = admit_input(server, handle, &text, command, revision).await {
        // The input is refused: an off-peak admission it made is withdrawn (no turn will start for it).
        server
            .context
            .off_peak
            .discard(handle.id().as_str(), command);
        return *ack;
    }
    // Fork: a queued input reserves its shared context before it is admitted (Node `admitInputCommand`).
    let reserved = match reserve_shared_context(server, handle, &input, command, admitted).await {
        Ok(reserved) => {
            if reserved.is_some() {
                publish_shared_context(server, bridged);
            }
            reserved
        }
        Err(refused) => {
            server
                .context
                .off_peak
                .discard(handle.id().as_str(), command);
            return Ack::refused(
                command,
                Status::Failed,
                "fault.command.executionFailed",
                refused,
                revision,
            );
        }
    };
    let requested = requested.unwrap_or(Requested::StartNow).as_str();
    live.remember_input(command, input_meta(envelope, &input, requested, admitted));
    let intent = input_intent(
        envelope,
        &input,
        kind,
        input.conversation_quotes.as_deref(),
        (requested, admitted),
        live.admit(),
    );
    // A goal is the kernel's `/goal <objective>` input (the snapshot shows the objective).
    let text = if kind == QueuedKind::Goal {
        format!("/goal {}", input.text.as_deref().unwrap_or_default().trim())
    } else {
        typed
    };
    let submit = Command::SubmitWith {
        intent: Some(Box::new(intent)),
        kind,
        text,
        content,
        delivery,
        execution,
        behind_held: false,
        // The start-now input is the promotion's own: it starts while its lease holds the foreground.
        lease: promotion.map(str::to_owned),
    };
    let kernel = send(handle, command, submit).await;
    if matches!(kernel, KernelAck::Rejected { .. }) {
        // The kernel refused the submit: its off-peak admission goes with it.
        server
            .context
            .off_peak
            .discard(handle.id().as_str(), command);
        // So does its reservation of the shared context (Node `cancelInputCommand`).
        if let Some(context) = &reserved {
            release_shared_context(server, handle, context, command).await;
            publish_shared_context(server, bridged);
        }
    } else {
        take_over_off_peak_run(server, handle.id().as_str(), &input).await;
    }
    let predicted = admitted;
    let admitted = acked_delivery(predicted, &kernel);
    if admitted != predicted {
        // The remembered admission follows the kernel's. Corrected and published in the session's pump, after the
        // events already received, so its frame cannot overtake or be overtaken by the pump's frames.
        let sink = bridged.sink.clone();
        let command = command.to_owned();
        bridged.run(Box::pin(
            async move { sink.readmit(&command, admitted).await },
        ));
    }
    let result = json!({"type": "inputAccepted", "delivery": admitted, "inputId": command});
    ack_of(
        kernel,
        Ack::accepted(command, revision, Some(result)),
        |reason| {
            Ack::refused(
                command,
                Status::Rejected,
                "guard.inputRejected",
                reason,
                revision,
            )
        },
    )
}

/// Node `sharedContextRefSchema`: `kind` is the literal and `context_id` is `z.string().trim().min(1)`. The ids are
/// trimmed in place, so the intent stores and the store looks up the trimmed value; a blank id or another kind is an
/// invalid payload.
fn normalize_context_refs(input: &mut Input) -> Result<(), String> {
    for reference in input.context_refs.iter_mut().flatten() {
        let id = reference["context_id"]
            .as_str()
            .map(|id| rust_cli_base::js::string::trim(id).to_owned())
            .filter(|id| !id.is_empty());
        let (true, Some(id)) = (
            reference["kind"] == rust_cli_kernel_api::shared_context::REF_KIND,
            id,
        ) else {
            return Err(
                "context_refs: a shared_context_import ref needs a non-blank context_id".to_owned(),
            );
        };
        reference["context_id"] = json!(id);
    }
    Ok(())
}

/// The context id of an input's first `shared_context_import` ref.
fn shared_context_of(input: &Input) -> Option<String> {
    let reference = input.context_refs.as_ref()?.first()?;
    (reference["kind"] == rust_cli_kernel_api::shared_context::REF_KIND)
        .then(|| reference["context_id"].as_str().map(str::to_owned))
        .flatten()
}

/// Fork: Node `admitInputCommand` for an input that is not started at once: the shared context goes `pending` to
/// `reserved` with the queue item as `sourceId`. The context id when it was reserved; `Err` with Node's error text when
/// it cannot be (the thrown `fault.command.sharedContextNotAttachable`), so nothing is admitted.
async fn reserve_shared_context(
    server: &Server,
    handle: &dyn SessionHandle,
    input: &Input,
    command: &str,
    admitted: &str,
) -> Result<Option<String>, &'static str> {
    let Some(context) = shared_context_of(input).filter(|_| admitted != "startNow") else {
        return Ok(None);
    };
    let moved = server
        .kernel
        .queries()
        .transition_shared_context(
            handle.id(),
            &rust_cli_kernel_api::store::SharedContextTransition {
                context_id: context.clone(),
                expected: vec!["pending".to_owned()],
                status: "reserved".to_owned(),
                source_id: Some(format!("queue_{command}")),
            },
        )
        .await;
    match moved {
        Ok(true) => Ok(Some(context)),
        Ok(false) => Err("fault.command.sharedContextNotAttachable"),
        Err(error) => {
            // No error text: a storage error can name the storage path.
            tracing::warn!(event = "protocol.shared_context.reserve_failed", error = %error, "reserving the shared context failed");
            Err("fault.command.sharedContextNotAttachable")
        }
    }
}

/// Fork: Node `updateSharedContextImport`: the store's state of the share goes to the session's subscribers (in its pump
/// task, after the events already received). Only the full shape is published (Node needs the share URL and the title).
pub(crate) fn publish_shared_context(
    server: &Server,
    bridged: &rust_cli_protocol_core::sessions::Bridged<crate::live::Live>,
) {
    let queries = server.kernel.queries();
    let session = bridged.handle.id().clone();
    let sink = bridged.sink.clone();
    bridged.run(Box::pin(async move {
        match queries.shared_context_state(&session).await {
            Ok(Some(state)) if state.get("contextId").is_some() => {
                sink.shared_context_changed(state).await;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(event = "protocol.shared_context.state_failed", error = %error, "reading the shared context state failed");
            }
        }
    }));
}

/// Fork: Node `cancelInputCommand`: the reservation of a refused input goes back to `pending`.
async fn release_shared_context(
    server: &Server,
    handle: &dyn SessionHandle,
    context: &str,
    command: &str,
) {
    let released = server
        .kernel
        .queries()
        .transition_shared_context(
            handle.id(),
            &rust_cli_kernel_api::store::SharedContextTransition {
                context_id: context.to_owned(),
                expected: vec!["reserved".to_owned()],
                status: "pending".to_owned(),
                source_id: Some(format!("queue_{command}")),
            },
        )
        .await;
    if let Err(error) = released {
        tracing::warn!(event = "protocol.shared_context.release_failed", error = %error, "releasing the shared context failed");
    }
}

async fn resolve(
    server: &Server,
    handle: &dyn SessionHandle,
    live: &crate::live::Live,
    envelope: &Envelope,
    revision: u64,
) -> Ack {
    let resolved: ResolvePayload = match payload(envelope) {
        Ok(resolved) => resolved,
        Err(ack) => return *ack,
    };
    let interaction = resolved.interaction_id.as_str();
    let option = resolved.answer.option_id.as_deref();
    // Fork (B3): a mode switch is one kernel step that checks the ask itself (Node `permissionGrantMode`).
    if let Some(mode) = option.and_then(grant_mode) {
        let others = || {
            server
                .bridge
                .sessions()
                .into_iter()
                .map(|bridged| bridged.handle.clone())
                .filter(|other| other.id() != handle.id())
                .collect()
        };
        return grant(handle, others, envelope, revision, interaction, mode).await;
    }
    let pending = handle.view().await.ok().and_then(|view| {
        view.pending
            .into_iter()
            .find(|(id, _)| id.as_str() == interaction)
            .map(|(_, request)| request)
    });
    let Some(request) = pending else {
        return Ack::refused(
            &envelope.command_id,
            Status::Noop,
            "proto.alreadyResolved",
            "the interaction is no longer pending",
            revision,
        );
    };
    let Some((offered, tool)) = Offered::of(&request) else {
        return resolve_elicitation(handle, live, envelope, revision, &resolved, &request).await;
    };
    let answer = permission_answer(
        option,
        offered,
        resolved.answer.free_text.as_deref(),
        resolved.answer.content.as_ref(),
    );
    // Fork (9.66): Refine refuses the call like a denial, so the card settles as cancelled.
    if let PermissionAnswer::Deny { .. } | PermissionAnswer::Refine { .. } = &answer {
        live.deny(&tool);
    }
    let command = Command::ResolveInteraction {
        interaction: InteractionId::new(interaction),
        answer: answer.into(),
    };
    // 与 Node 相同：ACK 不带 result（答案已经进了会话，投影随事件更新）。
    ack_of(
        send(handle, &envelope.command_id, command).await,
        Ack::accepted(&envelope.command_id, revision, None),
        |reason| {
            Ack::refused(
                &envelope.command_id,
                Status::Noop,
                "proto.alreadyResolved",
                reason,
                revision,
            )
        },
    )
}

/// Node `interaction-registry.ts` `resolvePermissionMode`: the grant's refusal for an ask it cannot grant.
const NOT_SUPPORTED: &str = "Full access is not supported for this interaction";

/// Fork (B3): the permission mode an answer's option grants (Node `permissionGrantMode`): `fullAccess` is yolo
/// (`BypassPermissions`), `allowAndSwitchGuarded` is guarded.
fn grant_mode(option: &str) -> Option<PermissionMode> {
    match option {
        "fullAccess" => Some(PermissionMode::BypassPermissions),
        "allowAndSwitchGuarded" => Some(PermissionMode::Guarded),
        _ => None,
    }
}

/// Fork (B3): answers a permission ask with a mode switch (Node `resolveInteraction` with `resolvePermissionMode`).
/// The session actor checks the ask, grants the mode and allows the call once in one step. A real grant answers
/// `resolvedBy` (the App writes its recent permission preference only from it). An ask pending in another session fails
/// like Node's registry (`Full access is not supported for this interaction`); an ask pending nowhere is a late answer,
/// accepted without a result (Node `interaction-background.ts`: a miss is an idempotent success). A refusal leaves the
/// ask pending and fails the command with the reason.
async fn grant(
    handle: &dyn SessionHandle,
    others: impl FnOnce() -> Vec<std::sync::Arc<dyn SessionHandle>>,
    envelope: &Envelope,
    revision: u64,
    interaction: &str,
    mode: PermissionMode,
) -> Ack {
    let command = Command::GrantPermissionMode {
        interaction: interaction.to_owned(),
        mode,
    };
    let option = envelope.payload["answer"]["optionId"].clone();
    let result = json!({
        "type": "resolveInteraction",
        "resolvedBy": {"clientId": envelope.client_id, "optionId": option},
    });
    let granted = Ack::accepted(&envelope.command_id, revision, Some(result));
    match send(handle, &envelope.command_id, command).await {
        KernelAck::Accepted {
            result: CommandResult::NotPending,
        } => {
            for other in others() {
                let pending = other.view().await.is_ok_and(|view| {
                    view.pending
                        .iter()
                        .any(|(id, _)| id.as_str() == interaction)
                });
                if pending {
                    tracing::warn!(
                        event = "protocol.permission_grant.refused",
                        mode = mode.node_name(),
                        "permission mode grant for another session's ask"
                    );
                    return Ack::refused(
                        &envelope.command_id,
                        Status::Failed,
                        "fault.command.executionFailed",
                        NOT_SUPPORTED,
                        revision,
                    );
                }
            }
            tracing::info!(
                event = "zcode_protocol.v4.interaction_already_resolved",
                "permission mode grant for an ask no longer pending (idempotent)"
            );
            Ack::accepted(&envelope.command_id, revision, None)
        }
        KernelAck::Accepted { .. } => granted,
        KernelAck::Duplicate => inbox::duplicate(&granted),
        KernelAck::Rejected { reason } => {
            tracing::warn!(
                event = "protocol.permission_grant.refused",
                mode = mode.node_name(),
                "permission mode grant refused"
            );
            Ack::refused(
                &envelope.command_id,
                Status::Failed,
                "fault.command.executionFailed",
                reason,
                revision,
            )
        }
    }
}

/// Fork: answers a question or plan approval (Node's interaction broker mapping, projection/elicitation.rs).
/// What a pending permission ask offers: its always-allow suggestions, and whether it offers always-allow at all
/// (not for a `once` or an `independent` ask; the projection shows allow once and deny only).
struct Offered {
    suggestions: Vec<rust_cli_kernel_api::permission::PermissionRule>,
    always: bool,
    /// Fork (F3b a): the ask offers "Always allow in this session" instead of the project option.
    session: bool,
    /// Fork (9.66, divergence 141): the ask is a workflow confirmation window (CreateWorkflow or AmendWorkflow): it offers
    /// Refine and takes the settings changed in the window.
    workflow: bool,
}

impl Offered {
    /// A permission ask's offer and its tool use; `None` for any other ask.
    fn of(request: &InteractionRequest) -> Option<(Self, ToolUseId)> {
        let InteractionRequest::Permission {
            tool,
            input,
            suggestions,
            tool_use,
            once,
            independent,
            session_allow,
            ..
        } = request
        else {
            return None;
        };
        let suggestions = if suggestions.is_empty() {
            vec![default_rule(tool, input)]
        } else {
            suggestions.clone()
        };
        let plain = !once && !independent;
        // Fork (F3b a): a session-allow ask swaps the project option for the session one (Node `session-always-allow`).
        let offered = Self {
            suggestions,
            always: plain && !session_allow,
            session: plain && *session_allow,
            workflow: is_workflow_window(tool),
        };
        Some((offered, tool_use.clone()))
    }
}

/// Fork: the rule `allowAlways` remembers for an ask without suggestions (an MCP tool), Node
/// `permission-options.ts` `defaultPermissionUpdates` (specs/fork-rust-agent-parity.md, "Always allow without
/// suggestions"). Without it nothing was remembered and the next call asked again. The rule itself is defined once
/// beside `PermissionRule`, shared with the TUI's ask.
fn default_rule(tool: &str, input: &Value) -> rust_cli_kernel_api::permission::PermissionRule {
    rust_cli_kernel_api::permission::PermissionRule::node_default(tool, input)
}

/// The answer to a permission ask for an option that is not a mode switch. `allowAlways` on an ask that does not offer
/// it is a deny, like any option the ask did not offer (Node `interaction-broker.ts`).
fn permission_answer(
    option: Option<&str>,
    offered: Offered,
    free_text: Option<&str>,
    content: Option<&serde_json::Map<String, Value>>,
) -> PermissionAnswer {
    let workflow = offered.workflow;
    let answer = match option {
        // Fork (9.66, divergence 141): Node `v4AnswerToPermissionResponse`: Refine with feedback is a refusal whose feedback
        // follows as a user message. An empty feedback, or Refine on any other tool, falls to the ordinary denial.
        Some("workflowRefine")
            if workflow && free_text.is_some_and(|text| !text.trim().is_empty()) =>
        {
            return PermissionAnswer::Refine {
                feedback: free_text.map(str::trim).unwrap_or_default().to_owned(),
            };
        }
        Some("allowOnce") => PermissionAnswer::Allow {
            remember: Vec::new(),
        },
        Some("allowAlways") if offered.always => PermissionAnswer::Allow {
            remember: offered.suggestions,
        },
        Some("allowSession") if offered.session => PermissionAnswer::AllowSession,
        _ => PermissionAnswer::Deny {
            feedback: free_text
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
        },
    };
    // Fork (9.66, divergence 141): Node `withWorkflowSettingsAdjustment`: the settings changed in the window travel with an
    // approval of CreateWorkflow or AmendWorkflow only (a refusal starts nothing), as the two keys the contract knows. The
    // tool parses them; one of the wrong shape voids the reply there, and the call runs as it was approved.
    if workflow
        && matches!(
            answer,
            PermissionAnswer::Allow { .. } | PermissionAnswer::AllowSession
        )
        && let Some(content) = content
    {
        let adjustments: serde_json::Map<String, Value> = content
            .iter()
            .filter(|(key, _)| ADJUSTABLE_KEYS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if !adjustments.is_empty() {
            return PermissionAnswer::Adjusted {
                adjustments,
                answer: Box::new(answer),
            };
        }
    }
    answer
}

/// Fork (9.66, divergence 141): the two tools whose confirmation window offers Refine and settings (Node
/// `CREATE_WORKFLOW_TOOL_NAME` and `AMEND_WORKFLOW_TOOL_NAME` in the broker).
fn is_workflow_window(tool: &str) -> bool {
    tool == rust_cli_kernel_api::tool_names::CREATE_WORKFLOW
        || tool == rust_cli_kernel_api::tool_names::AMEND_WORKFLOW
}

/// Node `WorkflowSettingsAdjustmentSchema`'s keys, the same list the tool parses.
const ADJUSTABLE_KEYS: [&str; 2] = rust_cli_kernel_api::tool_names::WORKFLOW_ADJUSTABLE_SETTINGS;

async fn resolve_elicitation(
    handle: &dyn SessionHandle,
    live: &crate::live::Live,
    envelope: &Envelope,
    revision: u64,
    resolved: &ResolvePayload,
    request: &InteractionRequest,
) -> Ack {
    use crate::projection::elicitation;
    let action = resolved.answer.action.as_deref();
    let content = resolved.answer.content.as_ref();
    let answer: rust_cli_kernel_api::orchestration::Answer = match request {
        // The caller answers permission asks itself; one reaching here is answered as a question would be.
        InteractionRequest::Question { questions, .. } => {
            elicitation::question_answer(questions, action, content).into()
        }
        InteractionRequest::Permission { .. } => {
            elicitation::question_answer(&Value::Null, action, content).into()
        }
        InteractionRequest::PlanApproval { .. } => elicitation::plan_answer(
            action,
            content,
            resolved.answer.free_text.as_deref(),
            live.current_config().1,
        )
        .into(),
        // Fork (F3b(c)): the App's answer, mapped to the server's result by the requested schema.
        InteractionRequest::McpElicitation {
            message,
            requested_schema,
            ..
        } => elicitation::mcp_answer(
            message,
            requested_schema,
            action,
            content,
            resolved.answer.free_text.as_deref(),
        )
        .into(),
    };
    let command = Command::ResolveInteraction {
        interaction: InteractionId::new(&resolved.interaction_id),
        answer,
    };
    ack_of(
        send(handle, &envelope.command_id, command).await,
        Ack::accepted(&envelope.command_id, revision, None),
        |reason| {
            Ack::refused(
                &envelope.command_id,
                Status::Noop,
                "proto.alreadyResolved",
                reason,
                revision,
            )
        },
    )
}

/// setFollowupMode（CAS）：跟进方式是协议保存的配置；裁决用会话 actor 的当前 revision（G1）。
async fn set_followup(
    server: &Server,
    handle: &dyn SessionHandle,
    live: &std::sync::Arc<rust_cli_protocol_core::sessions::Bridged<crate::live::Live>>,
    envelope: &Envelope,
) -> Ack {
    let command = envelope.command_id.as_str();
    let revision = match handle.view().await {
        Ok(view) => view.revision,
        Err(error) => {
            return Ack::refused(
                command,
                Status::Failed,
                "fault.command.sessionUnavailable",
                error.to_string(),
                0,
            );
        }
    };
    let wanted = match payload::<FollowupPayload>(envelope) {
        Ok(chosen) => chosen.mode,
        Err(_) => {
            return Ack::refused(
                command,
                Status::Rejected,
                "proto.invalidPayload",
                "unknown followup mode",
                revision,
            );
        }
    };
    if live.sink.followup() == wanted {
        return Ack::refused(
            command,
            Status::Noop,
            "proto.unchanged",
            "the followup mode is already set",
            revision,
        );
    }
    if envelope.base_revision != Some(revision) {
        return Ack::refused(
            command,
            Status::Stale,
            "proto.staleRevision",
            "the session changed",
            revision,
        );
    }
    if let Some(session) = &envelope.session_id {
        server
            .followups
            .lock_unpoisoned()
            .insert(SessionId::new(session), wanted);
    }
    // 增量在会话的泵任务里发（与内核事件的帧同一个顺序）。
    let sink = live.sink.clone();
    live.run(Box::pin(async move { sink.set_followup(wanted).await }));
    Ack::accepted(command, revision, None)
}

/// `v4/commands/query`：内存表，然后命令事实（G2）；都没有时 unknown。时钟探测带 `clock`。
pub async fn query(server: &Server, params: &Value) -> Result<Value, RpcError> {
    let received = server.context.now();
    let mut results = Vec::new();
    for key in params["commands"].as_array().into_iter().flatten() {
        let session = key["sessionId"].as_str();
        let command = key["commandId"].as_str().unwrap_or_default();
        let known = server
            .remembered
            .lock_unpoisoned()
            .get(&inbox::key(session, command))
            .cloned();
        let known = match (known, session) {
            (Some(ack), _) => Some(ack),
            (None, Some(session)) => stored_ack(server, &SessionId::new(session), command).await,
            (None, None) => None,
        };
        results.push(json!({
            "key": {"sessionId": session, "commandId": command},
            "result": known.map_or(json!("unknown"), |ack| ack.to_value()),
        }));
    }
    let mut reply = json!({"results": results});
    if params["clock"] == true {
        reply["clock"] = json!({
            "instanceId": server.instance,
            "receivedAt": received,
            "sentAt": server.context.now(),
        });
    }
    Ok(reply)
}

/// The stored verdict of a command the in-memory table no longer has. A queued input settled in the
/// `session_input` ledger answers first: the Rust agent also stores an `accepted` fact when it queues an input, which
/// Node does not (specs/fork-rust-agent-parity.md, Input ledger).
async fn stored_ack(server: &Server, session: &SessionId, command: &str) -> Option<Ack> {
    let queries = server.kernel.queries();
    match queries
        .settled_input(session, &CommandId::new(command))
        .await
    {
        Ok(Some(row)) => return Some(inbox::settled_input_ack(command, &row)),
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(event = "protocol.command_query.ledger_failed", error = %error, "reading the input ledger failed");
        }
    }
    queries
        .records(session, inbox::COMMAND_FACT)
        .await
        .ok()
        .and_then(|records| inbox::find_fact(&records, command))
}

/// Fork: Node's stop holds the following queue (specs/stop-queue-hold.md rules 1-4): a stop that will cancel a turn
/// while inputs are queued and the queue still drains pauses the drain first, so the turn end cannot promote the head
/// the user just stopped. The hold is written to the kernel before the interrupt (the session actor applies commands in
/// order), and released again when there was nothing to stop.
async fn stop(
    handle: &dyn SessionHandle,
    sink: &crate::live::Live,
    envelope: &Envelope,
    phase: Phase,
    revision: u64,
) -> Ack {
    let id = &envelope.command_id;
    let held = phase == Phase::Running
        && sink.has_queue()
        && sink.auto_drain()
        && matches!(
            send(
                handle,
                &format!("{id}:hold"),
                Command::HoldQueue { held: true }
            )
            .await,
            KernelAck::Accepted { .. }
        );
    let interrupted = send(handle, id, Command::Interrupt).await;
    if matches!(interrupted, KernelAck::Accepted { .. }) {
        if held {
            sink.hold_for_stop().await;
        }
    } else if held
        && let KernelAck::Rejected { reason } = send(
            handle,
            &format!("{id}:release"),
            Command::HoldQueue { held: false },
        )
        .await
    {
        tracing::warn!(event = "protocol.stop.release_failed", reason = %reason,
            "releasing the stop's queue hold failed");
    }
    ack_of(interrupted, Ack::accepted(id, revision, None), |reason| {
        Ack::refused(id, Status::Noop, "proto.nothingToStop", reason, revision)
    })
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
