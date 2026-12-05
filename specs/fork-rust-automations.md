# Automations and off-peak tasks on the Rust agent (fork)

Part of [fork-rust-agent-parity.md](fork-rust-agent-parity.md). The Rust agent (`packages/rust-cli`, `zcode-rs`,
selected with `ZCODE_FORK_AGENT_RUNTIME=rust`) must run desktop scheduled automations and off-peak tasks the way the
Node agent does. The Host, the scheduler and the storage do not change.

## Background: which side owns what

The parity list used to say that `automation/*`, `offPeak/*` and "every legacy `session/*` method they drive" answer
`-32601` on Rust. That is the wrong direction for half of them:

- `automation/create|update|list|delete|pause|checkTaskBinding` and `offPeak/create|list` are **agent→Host** requests.
  The Host serves them (`packages/services/src/zcode-agent/zcodeAgentService.ts` around 3556–3912). The agent only
  sends them, from its Cron and OffPeak tools (Node `bootstrap/src/zcode-protocol/automation-port.ts`,
  `offpeak-port.ts`). The Rust agent never has to answer them.
- The **Host→agent** methods on a run's path are the legacy `session/create` and `session/resume`, plus the v4
  `sendText` fields that mark an automation or off-peak turn.

| Owner                       | Owns                                                                                                                                                                                                                                                                                    |
| --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Scheduler process (desktop) | Claiming due rows, the run row (`runId = automationId:scheduledAt`), dispatch requests (`packages/desktop/src/scheduler/index.ts`)                                                                                                                                                      |
| Host                        | Tables `automations`, `automation_runs`, `off_peak_tasks` in `~/.zcode/v2/tasks-index.sqlite` (not the CLI `db.sqlite`); `dispatchCronRun` / `dispatchManualAutomationRun` (`desktop/src/host/index.ts`); run outcome (`cronRunLifecycle.ts`); manual-claim heartbeat; off-peak tickets |
| Agent (Node or Rust)        | The session and its turns; the turn-scoped automation identity and tool limits; the Cron / OffPeak tools, which reach the Host only through the agent→Host requests above                                                                                                               |

The agent never reads or writes the automation tables, so an automation created on one runtime is listed, run,
paused and deleted the same way on the other. Cross-runtime checks are about **sessions**: an automation bound to a
session (`targetTaskId`) resumes that session on whichever runtime is selected.

## Event order

A scheduled or manual run ("Run now" calls the same `dispatchCronRun` without waiting for the clock):

```mermaid
sequenceDiagram
  participant Sch as Scheduler
  participant H as Host
  participant A as Agent (Node or Rust)
  Sch->>H: CronRun {automationId, runId}
  alt new session (no targetTaskId)
    H->>A: session/create {workspace, mode, model, thoughtLevel, persistence:"deferred", titleGenerationEnabled:false, mcpServers}
    A-->>H: legacy snapshot (session not persisted yet)
  else bound session (targetTaskId)
    H->>A: session/resume {sessionId, workspace, mcpServers}
    H->>A: v4/command switchModelConfig (CAS), switchCollaborationMode
    H->>A: session/resume
  end
  H->>A: v4/command sendText {commandId=runId, text, automationId, toolDisallowlist:[CronCreate,CronUpdate,CronDelete], heldQueueDisposition:"keepQueueAndSend"}
  A->>A: persist the draft, admit the turn (inputId = commandId)
  A-->>H: v4/conversation/frame sessions-index phase running
  opt the run calls a Cron tool
    A->>H: automation/list or automation/pause (CronList, CronPauseSelf)
  end
  A-->>H: v4/conversation/frame sessions-index phase completedSuccess | completedInterrupted | error
  H->>H: markRunOutcome, release manual claim, mark task unread
  H->>A: session/read {runtimePolicy:"existing-only", contentProfile:"index"}
```

The Host settles a run only on an **observed non-terminal → terminal** phase change in the
`sessions-index/<workspaceKey>` topic (`zcodeTaskIndexSyncer.ts` around 844). A run whose session never shows a
non-terminal phase stays "running" forever. That is the headline acceptance scenario of slice 1.

CronCreate inside an ordinary user turn:

```mermaid
sequenceDiagram
  participant A as Agent tool CronCreate
  participant H as Host
  A->>A: refuse if the turn carries an automation id
  A->>H: automation/checkTaskBinding {targetTaskId: own session, workspace}
  Note over A,H: -32601 only: fall back to automation/list and filter by targetTaskId; any other error fails closed
  A->>H: automation/create {cronExpr, prompt, title, recurring, modelSelection, mode, targetTaskId, ...}
  H-->>A: {automation}
  A->>A: freeze the session title to the automation title
```

## Slices

### Slice 1: run dispatch (Host→agent)

1. **`session/create`** (Node `server-operations.ts` `createSession`). Params validated by the inbound schema
   (`zcodeSessionCreateParamsSchema`, strict). The session is created through the v4 `createSession` path without a
   first input, so it stays a draft until the first accepted input persists it (Node `persistence: "deferred"`);
   `"immediate"`, Node's default when the field is absent, persists it at create. `model` with `thoughtLevel` as its
   reasoning level chooses the selection (`thoughtLevel` without `model` is the level of the default model, the one the
   create picks; a `model` that is not an object is refused), `mode` the permission mode, `incognito` the profile
   (validated like v4). Like Node `resolveSupportedAppThoughtLevel`, a trimmed `thoughtLevel` the target model does
   not offer in the model directory is skipped with a warning (the workspace default may come from a previous model)
   and the model keeps its own level. A model the directory does not list, or an empty directory, offers no level, so
   the level is skipped too (Node lists `[]` for a model its registry does not own, `session-facade.ts`), and so is a
   level whose `model` names no provider and model id (logged).
   `titleGenerationEnabled: false` turns off model-generated titles for the actor's lifetime (Node
   `titleGeneration: {enabled: false}`, kernel `Command::DisableTitleGeneration`); the first input still names the
   session. Any id that already exists (live, stored or soft-deleted) is refused with `-32602 "sessionId already
exists"`; the check runs with the create under the reservation gate (`Existing::Refuse`), so a concurrent create
   of the same id cannot slip between them. The answer is the legacy snapshot of `session/read` (the Host validates it with
   `zcodeSessionStateSnapshotSchema`). Fields the Rust agent cannot honour refuse the request with `-32602`
   `"<field> is not supported by this agent"` instead of being dropped: a non-empty `toolAllowlist` / `toolDenylist`,
   `importedHistory`, `parentSessionId` and `executionWorktree` (none of them is sent on the automation path; the
   message names no unrecognized key, so the Host's compatibility retry does not run without them). `mcpServers`,
   `additionalDirectories`, `offPeakToolEnabled` and `dynamicWorkflow*` are accepted and ignored, as on the v4 path.
2. **`session/resume`** (Node `resumeSession`): opens a stored session (cold) or returns the live one and answers the
   legacy snapshot. `thoughtLevel` is ignored, as in Node (its resume path never reads it; `server-operations.ts`
   reads `thoughtLevel` only in create and `setThoughtLevel`). A non-empty tool list refuses like create. A missing session answers the same error as
   `session/read`.
3. **`session/setMode`, `session/setThoughtLevel`, `session/setModel`**: apply the change through the session actor
   (the same commands as `switchCollaborationMode` / `switchModelConfig`) and answer the legacy snapshot. The Host uses
   them as fallbacks (`setMode` for `auto`, `setThoughtLevel` after a create schema rejection). Divergence:
   `persistAsWorkspaceLastUsed` is ignored (the switch only changes the session); the Host's automation path never
   relies on it, it switches models through v4 `switchModelConfig`. Each call is its own command (a fresh command id:
   the actor dedupes ids for its lifetime), and a refusal without a message names its status and reason code. The v4
   route guard runs first: a session whose prepared worktree is not active refuses like v4 (`v4 command session not
found`) before it is opened. `setThoughtLevel` reads the model from the session (its view), not from the
   projection, which learns of a `setModel` just applied only when its event arrives. A session's model and mode
   switches (these three and v4 `switchModelConfig` / `switchCollaborationMode`) take one switch turn at a time
   (`Live::config_switch`, Node `runSessionModelConfigMutation`): each reads the session's config, decides
   `config.unchanged` and sends its command inside its turn, so concurrent requests apply in arrival order,
   `setThoughtLevel` reads the model once, and neither can revert or mask another switch. A draft's config applied at
   its activation and an `editUserQuery` model switch take the same turn (Node runs `applyRequestedSessionConfig`
   inside the mutation; the edit compares against the session's model, not the projection). Node's lock covers model
   and reasoning only, and its `setMode` is not under it; the Rust mode switch awaits the actor, so it also takes the
   turn, which only orders it and changes no outcome. A `setThoughtLevel` without a `thoughtLevel` is refused as invalid
   params (`thoughtLevel is required`), as in Node; an empty one is the schema's refusal. A failed `"immediate"`
   persistence drops the draft and the runtime and reports the session `unloaded` before answering a generic error
   (the store's text can name the storage path), so a retry with the same id is not refused as existing.
4. **`sendText` turn identity** (Node `prompt-turn.ts`): `automationId` (trimmed, non-empty) and `toolDisallowlist`
   ride on the input's execution and apply to that turn only (a queued input keeps its own). The turn's tool list
   drops every name in the disallowlist, plus CronCreate/CronUpdate/CronDelete when the turn has an automation id.
   CronPauseSelf is offered only on a turn with an automation id and pauses only that id. A turn's automation id is
   never derived from `commandId` or `inputId`. A hidden tool the model calls anyway is refused at the tool pipeline
   (`No such tool available`) before any hook runs; Node only refuses there in the Cron handlers, so the Rust side is
   stricter (fail-closed): without the session's view (its actor stopped) the turn may be an automation run, so the
   gate refuses CronCreate/CronUpdate/CronDelete and CronPauseSelf; the Host's disallowlist cannot be known then.
   The tool listing keeps default limits in that state, so it may still offer CronCreate/CronUpdate/CronDelete that
   the gate then refuses (`No such tool available`): fail-closed, and only once the session's actor or the child's
   agent is gone (the sinks' `view` answers `None` only then).
   The limits travel with their own input end to end: the actor starts the turn with the limits of the input it
   starts (no pending slot), a queued input with limits is never merged into a batch with other inputs, and an input
   with limits is never steered into a running turn (it queues and opens its own turn). An input that named no mode
   or plan (an automation run) records `keepsSessionState`: it leaves the session's mode and plan alone when it
   starts, and the queue projection shows no mode for it. Bash, compaction, cron and goal turns carry no limits.
   Known boundary: subagents take the session's tool config, not the turn's (Node child runtimes read
   `config.toolDisallowlist`). Node registers no Cron tool for a `subagent_child` (`runtime-tools.ts`
   `mainAutomationToolsIncluded`); slice 2 (#449) does the same for desktop subagents and forks (`agents/src/spawn.rs`
   `NodeChild` and `ToolRule::node_child`), so a subagent of a run sees no Cron tool.
   Telemetry (Node `automationAdmission`): the run's `turn.started` fact carries `automationId`, and `taskTrigger`
   (`manual` / `schedule` plus `scheduledAt`) when its `sourceCommandId` is that automation's run id
   (`parseAutomationRunId`). A run gets no renderer send acknowledgement, so the Host seeds the run's `agent_step` /
   `message_completion` from these fields. Owner: sendText remembers the input's automation id with the input
   (`InputMeta`, the projection's per-command record, written only by sendText and the queue's send-now); the
   telemetry observer reads it when that command's `TurnStarted` arrives.
5. **`session/list`** keeps answering an empty list: the Host's directory lookup treats a missing entry as "no parent
   chain" and continues.

### Slice 2: Cron tools under the desktop agent (agent→Host)

Under the desktop agent (`node_desktop`), the Cron tools are Node's five: CronCreate, CronUpdate, CronList, CronDelete,
CronPauseSelf (`core/src/tool/handlers/cron.ts`). Their provider contracts (name, description with the `Usage:` list of
model instructions, input JSON schema) are generated from Node's TypeScript by
`scripts/fork-rust-agent/automation-tools.mts` into `packages/rust-cli/crates/tools/assets/node_automation_tools.json`
(`pnpm rust-agent:automation-tools:update` writes it, `pnpm rust-agent:automation-tools:check` in CI), never copied by
hand. The local file store
(`.zcode/scheduled_tasks.json`, `tools/src/cron_durable.rs`) and the Claude-style Cron tools are **not** assembled for a
desktop session, so a schedule is never fired twice and every schedule shows in the Automations UI. ScheduleWakeup
(`/loop`) is not a Cron tool and is unchanged. The TUI keeps its local cron.

Owners (Node layering):

- **Tools** (`tools/src/automation_tools.rs`, Node `cron.ts` plus the param mapping of `automation-port.ts`): parse and
  check the input (Node's zod refinements, strings trimmed like zod), refuse on a restricted turn, run the bound-session
  check, build each request's params (selection, mode, target, relative delay, interval carrier), and build the output
  `{automation, message}` / `{automations}` / `{deleted, id, message}` / `{paused, id, message}` with Node's texts,
  sent to the model and the UI as compact JSON (the chat card parses the row's `output.text`). The whole call (the
  binding check and the create included) has Node's one 30 s deadline (`Tool execution timed out after 30000ms`).
  Optional fields refuse `null` except where Node's schema allows it (CronCreate `delayMinutes`, CronUpdate
  `maxRuns`).
- **Port** (`kernel-api` `AutomationPort`, implemented by `protocol-zcode/src/automation_port.rs`, Node
  `requestClient`): the transport only. It adds the owner session's `workspace` ref (`Context::workspace_ref`, the
  same construction the account-credential request uses), keeps the Host's JSON-RPC error code, and checks the
  result against the method's reply schema (inbound schema). It fails closed before sending: a method without a reply
  schema, or params that are not an object, answer an `AutomationError` (no code) instead of an unchecked request.
- **Session** (`SessionOps::freeze_title`, Node `setCustomSessionTitle`): after a successful create the tool asks its
  session to take the automation title as a custom title; a subagent's request goes to its owner session.
- **Telemetry** (`protocol-zcode` telemetry observer, Node `cronCreateAutomationId`): a successful CronCreate's
  `tool.lifecycle` completion fact carries the created `automationId`, read from the tool's JSON output
  (`automation.automationId`); a failed call or other output adds nothing.

Rules:

- A turn is _restricted_ when it carries an automation id, or when its disallowlist hides all three mutation tools
  (Node `isAutomationMutationRestrictedTurn`). CronCreate, CronUpdate and CronDelete refuse on it
  (`<Tool> is not allowed while running a scheduled automation.`) before any request. CronPauseSelf refuses without an
  automation id (`CronPauseSelf is only available while running a scheduled automation.`) and pauses only that id.
  Like Node (`assertNotAutomationTurn` before the parse), the refusal comes before the input refinements; the JSON
  schema (CronList and CronPauseSelf take `{}` with no extra key) is checked first on both runtimes.
- A mutation that cannot read the session's view (the actor is gone) cannot tell a restricted turn apart and refuses
  (`Session state is unavailable.`) before any request.
- No subagent child has a Cron tool under the desktop, a fork included (Node registers them for the main session only;
  a fork keeps the main thread's registry otherwise). A child turn carries no automation limits, so this is also what
  keeps an automation run's mutations out of its subagents.
- CronCreate refuses in a session already bound to an automation (`automation/checkTaskBinding`); `-32601` alone falls
  back to `automation/list`; any other failure refuses with the bound-session check error.
- CronCreate sends the session's selection as `modelSelection`, read from the same view as the turn's limits (Node
  reads the runtime selection once), and its base permission mode as `mode` (Node
  `getMode()`: plan is a separate switch, so a task created in plan mode keeps the base mode; Node names, `auto` →
  `build`), `targetTaskId` = the owner session id, `relativeDelayMinutes` / the interval carrier / `maxRuns` and
  `recurring` exactly as `automation-port.ts`. CronUpdate sends `recurring: true, maxRuns: null` with an interval
  carrier.
- Every request carries the owner session's `workspace` ref (`sessionWorkspaceRouting`).
- CronCreate, CronUpdate, CronDelete ask for approval (Node `needsApproval: true`: the generic chain asks unless a
  bypass mode or an allow rule); CronList and CronPauseSelf are allowed.
- Exposure: Node's desktop agent runs with the Host's `toolSearchMode` (default `off`), so by default its first request
  carries the Cron contracts directly. zcode-rs reads the same setting per session
  ([fork-rust-tool-search-mode.md](fork-rust-tool-search-mode.md)); `off` keeps deferred plugin MCP tools advertised inline
  like Node's, and `ENABLE_TOOL_SEARCH` is ignored under the app-server. With the Host's `local` or `auto` the tool-search
  rules apply to the Cron tools as to every tool.
- Subagents get no Cron tools under `node_desktop` (Node registers them for the main session only).
- The five Cron names are one list (`tool_names::CRON_TOOLS`), read by the main-session-only rule and by the incognito
  `automationTools` switch, which hides all five.
- Incognito `automationTools: false` removes all five.
- Remote workspaces: a session whose workspace key is a well-formed remote identity (`remote:ssh|wsl|docker|server:...`,
  `kernel-api` `remote_identity`) has all five Cron tools hidden, with or without an incognito profile (Node
  `resolveSessionToolDenylist` adds `REMOTE_AUTOMATION_TOOL_NAMES` to the session denylist: a remote workspace has no
  reliable trigger boundary for the Host's scheduler). A malformed `remote:` key is not remote there either. The rule is
  one predicate in the per-session tool gate (`ext` `incognito.rs`, `IncognitoTools::hides`), so the tool snapshot,
  ToolSearch and the call-time check agree, and it reads the workspace recorded for the session at every call (create,
  resume and cold open alike). The off-peak tools are not affected.
- On a restricted turn the turn limits already hide CronCreate/CronUpdate/CronDelete, so the tool pipeline refuses a
  call to them first (`No such tool available`, slice 1); the tools' own refusal is the second line, as in Node.
- No local schedule runs under the desktop Host: the app-server assembles no `.zcode/scheduled_tasks.json` store (a
  job left there would fire beside the Host's automations), and the builtin `/loop` skill, which schedules through
  this process's own cron, is not offered (Node's desktop agent has no `/loop`). ScheduleWakeup stays registered.
  The runtime owns both rules: with `Extensions::automation` set the local cron gets no store whatever `cron_store`
  holds, and `ExtConfig::host_automations` is derived from the port, so no entry point can set one without the other.

## Create limit recovery

Node closes the turn's tool recovery after a create limit error (`AutomationCreateLimitError`; sources turn-control.ts,
batch-runner.ts, turn-tools.ts, turn-tool-visibility.ts, turn-model-step.ts, turn-stop.ts). zcode-rs does the same:

1. Detection: a failed `CronCreate` whose Host error message contains `AUTOMATION_CREATE_LIMIT_REACHED` (Node
   `isAutomationCreateLimitError`: the code or the message; the Host reply carries it in the message). Other Cron
   tools and other errors are ordinary tool errors. The tool returns `ToolError::AutomationCreateLimit`.
2. The failure hooks still see the raw error text. The model sees this fixed text as the result (no
   `<tool_use_error>` wrapper): "Automation creation was not performed because the global retained-task limit of
   20 was reached. This limit cannot be recovered automatically in the current turn. Do not list, delete,
   overwrite, retry, or use another tool. Reply once in the user's language that they must manually delete an
   existing task on the Automations page and then retry."
3. The result carries a turn flag (`ToolExecution::automation_limit`). Calls of the same batch that have not
   started (queued behind it, or arriving later in the stream) are not run; each gets the error result "Tool
   cancelled because a previous tool result requested a turn stop." Calls already running finish.
4. After the batch commits the loop goes on as a text-only continuation: the next request carries no tools, and
   none of the tool search or MCP catalog. Steers are not drained into it.
5. A reply in that state drops its tool calls (a warning is logged). When the reply has no text left, its text is
   the fallback: Chinese "定时任务已达到 20 个上限，本次未创建。请前往“自动化”手动删除一个已有任务后重试。" when the
   turn's input has a Han character (`\p{Script=Han}`), else "The limit of 20 scheduled tasks has been reached, so
   no task was created. Manually delete an existing task on the Automations page, then try again." The input is
   the last human prompt of the history.
6. That reply ends the turn as completed: no Stop hooks, no guide drain, no output-token continuation, no
   context-overflow recovery. It is not the plan-exit `stop_turn`.
   Differences kept: Node cancels the parallel groups after the failing one; zcode-rs cancels what has not started. A
   concurrency-safe call that is already running when the limit result arrives is not cancelled in either.

Known gaps (no zcode-rs mechanism yet, stated rather than invented):

- The Host's `toolSearchMode` preference (`auto | local | off`, read from `session/requestRuntimePreferences` when a
  runtime is created or cold-resumed, inherited by forks) is not read. In zcode-rs the setting is process-wide
  (`limits.request.tool_search`, one `ToolCatalog`, `/context` and usage), so reading it needs one per-session
  preferences snapshot as the owner and every consumer moved onto it. It stays open.

### Slice 3: off-peak

Target (unchanged): OffPeakCreate / OffPeakList through `offPeak/create|list`, registered only when the Host enabled
them (`offPeakToolEnabled` on create/resume or `workspace/updateOffPeakToolPolicy`); the `sendText` off-peak fields
(`offPeakTaskId`, `offPeakRunType`, `modelExecution.offPeak`), the `v4/offPeak/lifecycle` notifications matched on
`executionId`, and `v4/conversation/offPeakControl` (`replace_ticket`, `cancel`). The policy flip is recorded under "Policy flip" below:
`workspace/updateOffPeakToolPolicy` stores the policy and answers it as stored.

**As built (layer A, branch `feat/rust-offpeak-slice3`).** Layer A is the tool surface, the Host port and the turn
identity. Layer B (the execution runtime: lifecycle notifications, control, ticket binding, background work, takeover)
is built, in the sections below. The policy flip is the last step and is recorded there.

Why layer B came after layer A: a Host-dispatched off-peak run needs its model requests to carry the ticket
(`modelExecution.offPeak.ticketId`, `requestAuth`) and to wait for and replace it on the provider's expiry code
(Node `core/src/runtime/off-peak/model-binding.ts`, `lifecycle.ts`). That needed a per-request ticket path, which the
"per-call override" decision below added. Flipping the policy before that existed would have let the Host create
tasks whose runs bill the plan quota.

Owners:

| Owner                                                                      | Owns                                                                                                                                   |
| -------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| Host                                                                       | `off_peak_tasks`, the `offPeak/create                                                                                                  | list` answers, ticket issue and dispatch, the policy |
| Tools (`tools/src/off_peak_tools.rs`)                                      | Parse, the bound-session check, `offPeak/create` params, output and Node's error texts; the 30 s deadline; refusal on an off-peak turn |
| Port (`kernel-api/src/off_peak.rs`, `protocol-zcode/src/off_peak_port.rs`) | The transport only: the `workspace` ref, the reply check against the inbound schema, the Host's error code                             |
| Turn (`kernel-api/src/turn_limits.rs` via `sendText`)                      | `OffPeakCreate` hidden on the turn whose input carries `offPeakTaskId` (Node `OFF_PEAK_EXECUTION_TOOL_DENYLIST`)                       |
| Inbound schema (`scripts/fork-rust-agent/inbound-schema.mts`)              | Reply shapes of `offPeak/create` (the `ok` union) and `offPeak/list`                                                                   |

Wire:

- `offPeak/create` params: `{workspace, title, prompt, permissionMode?, model?, thoughtLevel?, boundSessionId}`.
  `boundSessionId` is the calling session. The reply is `{ok: true, task}` or
  `{ok: false, failureStage, errorCategory, errorCode}`; a failure keeps its classification (Node
  `createProtocolOffPeakPort`).
- `offPeak/list` params `{workspace}`; reply `{tasks: [...]}`.
- Event order for OffPeakCreate: the turn refusal, then `offPeak/list` (the bound check: a non-terminal task with
  `sessionId` = the calling session refuses; a list error fails closed with Node's text), then `offPeak/create`, then
  the Node error text for each `errorCategory`/`errorCode`. The 30 s deadline covers both requests.

Recursion guards, three deep as in Node: the turn denylist hides OffPeakCreate, the handler refuses on an off-peak turn,
and the port refuses with Node's text ("Cannot create an idle-time task while running an idle-time task.") before it
sends anything when the owner session has a run that has not ended (`OffPeakRuns::has_open_run`). Node sets
`activeOffPeakTaskId` at admission and restores it at turn end; here the run is the flag, it opens with its turn and
closes when the run ends, which also covers a run kept open by background work. The turn's task id is the explicit
`offPeakTaskId`, else the input id of a resumed dispatch (`offpeak-<id>[:resume:<id>]`, Node
`resolveTurnOffPeakTaskId`), so such a turn hides OffPeakCreate too (`resolve_off_peak_task_id`).

Node divergences kept: the title is not frozen (Node `createProtocolOffPeakPort`). OffPeakCreate needs approval;
OffPeakList does not.

Layer B is built (see below): `v4/offPeak/lifecycle` notifications, `v4/conversation/offPeakControl`, the ticket
authority and model binding, background work, takeover, and the per-session run record (`OffPeakRuns`). The
`offPeakToolEnabled` create and resume flags are recorded per session (`record_off_peak_flag`).

### Slice 3 layer B: decision needed before the model binding

Decision (2026-11-17): **option 1, the per-call override**, approved by the user. The model request gains an optional
ticket field, default `None`. `request_auth` takes an early branch when it is set. The wait, `replace_ticket` and retry
state stays in the agent. Ordinary turns are unchanged. The policy flip is the last commit, and only if the whole slice
works.

Status: the decision is recorded. The independent parts (lifecycle, notifications, control, registration) and the
binding are built on `feat/rust-offpeak-slice3-b`. The note below is the original options analysis.

**As built (binding, commit `8217f9f28`).** `kernel-api/src/off_peak_ticket.rs` defines `OffPeakTicketSource`
(`acquire`, `refused_as_expired`, `expired`) and `TicketSource`, carried by `RequestOptions.off_peak_ticket`
(`#[serde(skip)]`, identity equality, so traces and queued inputs never carry it). `EndpointQuery.ticket` is `None`
for every ordinary request. Platform `endpoint()` takes the ticket's credentials before the ordinary source; with no
credentials of its own it falls through to the ordinary source (Node `requestAuth ?? source`) and names the ticket in
`x-off-peak-ticket-id`. The transport's `Connect::fail` renews an attempt refused as expired (Head phase only, before
any output): `expired(ticket_id)`, then re-resolve on the renewed ticket, then resend. The renewal consumes no retry
budget and is reported as a `Retrying` notice with delay 0 at the same attempt number.

Divergences kept: the renewal is a `Retrying` notice (Node emits lifecycle `waiting_ticket` instead); a refusal
after output was delivered is not renewed (Node: `delivered` rethrows); `refused_as_expired` checks the run's
provider and code, so the provider id is matched by the source, not by the transport.

**As built (run, turn hooks, ticket source).** `protocol-zcode/src/off_peak_ticket.rs` (`RunTickets`) is the run's
`OffPeakTicketSource`: `acquire` waits on the run's lifecycle (a `tokio::sync::Notify` woken on every change) until the ticket is
usable, then returns its id and the credentials of its `replace_ticket` (None for the start ticket). `expired` runs
Node `ticketExpired`: a stale ticket retries at once, a current one waits for the renewal; a cancel fails the waiters
with `off_peak_cancelled`. `refused_as_expired` matches the run's provider and its `providerErrorCode` or 3102/3106.

**Who reads the expiry codes.** Node reads 3102 and 3106 from any provider business error (`offpeak-retry.ts`), whatever
the host. Rust read them only from `ModelError::provider()`, which only the Zhipu classifier attaches, and the classifier
was chosen by the base URL host. A run behind another origin (a proxy, a loopback mock) therefore saw a plain
`InvalidRequest`, sent no `ticket_needed`, and the Host marked the run failed with no reason instead of
`off-peak-ticket-expired`. Rule: `Route::refusal_vendor`, the table a non-2xx response head is read with, answers `Zhipu` for any
endpoint that carries the off-peak ticket header (`TICKET_HEADER`, name compared case-insensitively), whatever its host.
Only such a request is affected, and only its response head: the stream decoder keeps the host's vendor (a renewal is
asked for only on a refusal before the stream opened). A request without the header keeps the host rule. Event order for a ticketed request on a non-Zhipu origin: the response
(HTTP 400, body code 3106) is classified with the Zhipu rules, so the error carries provider code 3106;
`refused_as_expired` accepts it, the attempt calls `expired(ticket)` once, the run sends `waiting_ticket` then exactly one
`ticket_needed`, and the request resends on the renewed ticket without spending a retry.

A `sendText` carrying `modelExecution.offPeak` is admitted as a pending run (`admit_off_peak_run`: it needs a model and
an `offPeakTaskId`, else `off_peak_execution_identity_missing`; its execution id is trimmed like the turn's limits, and a
blank id is the same missing identity; a session with an open run refuses it). The run opens when
its turn starts (`turn_started`, Node `prepareOffPeakTurn`), so an input refused after admission, or dropped from the
queue, opens nothing and blocks nothing. An admitted input the kernel refuses (`guard.inputRejected`) or whose draft cannot
be admitted is removed from the pending runs at once (`OffPeakRuns::discard`). A createSession whose `firstInput` carries
`modelExecution.offPeak` is refused before anything is created (`off_peak_first_input_unsupported`), on every create
route. `startNow` carrying `modelExecution.offPeak` takes the foreground lease, preempts the running turn and then
goes through the same admission as any other off-peak input (`send_text_now` calls `send_text`, Node `forceStartNow`):
the run opens with the turn, and a start that fails withdraws the admission. A queued off-peak input's edited model is
the run's model, and its edited provider the run's provider (`set_pending_provider`).

**User takeover (layer B, rest).** A user input that brings its own `modelSelection` while the session has an open run
takes the run over (Node `acceptOffPeakUserTakeover`, called where the input's selection is applied). The run's own
input (`modelExecution.offPeak`) never does. `take_over_off_peak_run` runs after the kernel accepted the submit, so a
refused input takes nothing; it sends the notifications and stores the user's model on the run.

```mermaid
sequenceDiagram
  participant U as User input (sendText with modelSelection)
  participant R as OffPeakRuns (lifecycle)
  participant Q as Run's turn (query loop)
  participant H as Host
  U->>R: take_over(session, selection) after the kernel accepted
  R-->>H: user_takeover, state_changed running_user
  Note over R: pending renewal dropped, late replace_ticket refused, new children bind to the user's model with no ticket
  Q->>R: user_selection() at the top of the next request round
  R-->>Q: the user's model
  Q->>Q: switch selection, drop the ticket from its requests
  Q->>R: turn_finished (round released)
  R-->>H: ticket_released
  R-->>H: state_changed completed, completed (once no work is left)
```

The lifecycle has the `running_user` state and the `user_takeover` event again (`user_owned`, `take_over`). While a model
round of the run is open the ticket stays with it; it is released when the last round ends. The query loop reads
`OffPeakTicketSource::user_selection` once per request round (`RunScope::user_took_over`), so the new model applies at a
request boundary, never inside a request. Only the main turn moves (Node `refreshOffPeakTurnAfterTakeover` is called by
the main turn, never by a child turn): the loop checks the query source, so a subagent that is already running keeps the
model and the ticket it was bound to. Each taken-over selection replaces the previous one (`take_over` on a run that is
already the user's only stores the latest selection and sends nothing), as Node reads the session's current selection
every time. A request that waits for a ticket when the takeover happens ends as cancelled, where Node refreshes the turn
onto the user's model and retries.

Subagent binding, as Node `getOffPeakExecution(this)`, `runExploreAgent` with `createChildBinding`, and
`resolveSubagentSelection`. Every start of a subagent, a resume included, reads the session's current open run; the run the
child was spawned in does not matter. `spawn::run_loop` makes one call, `OffPeakPort::child_binding(root session)`, which
answers the run's execution, the child's model and its ticket together, taken in one step under the run's lock
(`OffPeakRuns::bind_child`). A takeover cannot land between the choice of the model and the ticket, so a child never sends
the run's model without the ticket that goes with it. The binding sets `QueryRequest.off_peak_execution`,
`QueryRequest.off_peak_ticket` and the selection, and `LiveAgent.off_peak_execution` (so the child counts in the run's
work from its start, also when a normal-turn child is resumed inside a run).

| Run when the child starts | Child's model                              | Child's ticket                      |
| ------------------------- | ------------------------------------------ | ----------------------------------- |
| open, not the user's      | the run's model, over a pinned one         | yes, and a round of the run is held |
| open, taken over          | the user's latest model, over a pinned one | none                                |
| none (ended or never)     | its definition's model, else the session's | none, and it counts for no run      |

With no open run the child runs on `LiveAgent.selection`, which is chosen at spawn and refresh from the session's own
selection and the definition, never from the model of the off-peak turn it was spawned in (the Agent tool and a desktop
resume read `RunView.selection` when the parent run is an off-peak run). So a child resumed after its run ended cannot
keep the run's model. A workflow actor is never bound.

**Who decides before the binding.** Node validates a subagent's own model only when the run does not override it:
inside an open run the run's selection (the user's for a taken-over run) replaces the child's model
(`subagent.ts` `modelOverride`, `subagent-selection.ts`), so an incomplete profile model (for example no reasoning
level) is never looked at. Rust refused such a definition (`reasoning-level-missing`) in `AgentCatalog::selection_refusal`
before `spawn::run_loop` reached `child_binding`. Rule: `OffPeakPort::overrides_child_selection(root session)` is a
read-only probe (no round is retained, nothing is sent) that is true when the session's run is open (not terminal) and
holds the selection the child would get: the run's selection, or the user's selection once the run was taken over. The
Agent call and the SendMessage resume skip `selection_refusal` when it is true for the parent's root session. In all
other cases (no run, terminal run, a run without a selection) the refusal stays. The model the child runs on is still
decided only by `child_binding` at spawn, so the probe and the binding can differ only if the run changes in between;
then the child runs on what `child_binding` answers.

The held round (`RunTickets::holding_a_round`, released when the child's source is dropped) is what lets a child bound
before a takeover keep its ticket through it, as Node's binding does; the ticket is released with the last round. A child
keeps its binding: only the main turn moves at a takeover.

Other sources. A request carries a ticket only when its owner bound it (`QueryRequest.off_peak_ticket`) or when it is a
main turn that names its execution (the port resolves the ticket). `QueryLoop::run` never looks a ticket up for a
subagent. Compaction runs on the turn's model, so the main loop hands the summary request the turn's ticket
(`CompactRequest.off_peak_ticket`, `RunScope::ticket_now`), as Node compacts on the turn's bound model; after a takeover the
turn has none and the summary goes on the user's model. Title generation, side requests and the workflow engine do not
carry an off-peak execution here, except the session title (next paragraph).

Session title of a run (Node `retainTitleModelContext`). Node's title sidecar of a turn that names an off-peak
execution, while that run is open and not the user's, runs on the run's selection with a binding of its own
(`createBinding`: a held idle round, the run's ticket and credentials). A run the user took over, or an ended one,
gets the session's ordinary selection and no ticket. The binding is taken when the title is enqueued, inside the
turn and before the run's own round is released, so a run with no other work stays open until the title request
ends. zcode-rs does the same: the session actor starts the first-input title after the turn completed, and when that
turn belongs to an open run it asks `OffPeakPort::bind_title(session, execution)` before it appends `TurnFinished`
(which is where the Host releases the turn's round). The answer is the run's selection and a ticket source that holds
a round of the run until it is dropped (the title task's end, a stale drop or a cancel). The title request is made on
that selection (`small_fast_model` is the identity) with `RequestOptions.off_peak_ticket` set, so it posts to the
off-peak URL with the ticket id and the first ticket's credentials, as the run's other requests. Only the session
title of a completed turn is bound: a goal summary, a title of a turn that did not complete and a title with no run
keep the session's selection and no ticket (the retry of a title, started by a later turn of the run, is bound by that
turn). A taken-over, ended or other run is not bound (`a_user_owned_run_binds_no_title`, protocol-zcode). Tests: `a_title_of_a_run_turn_is_bound_to_the_run` and
`a_title_without_a_run_keeps_the_session_model_and_no_ticket` (session, `off_peak_tests.rs`),
`a_title_binding_holds_a_round_until_it_is_dropped` (protocol-zcode, `off_peak_port_tests.rs`).

Context prefix after a takeover (Node `refreshOffPeakTurnAfterTakeover` calls `rebuildContextPrefix`): Node caches the
harness text in the turn's request entries, so it rebuilds them when the model changes. zcode-rs keeps no stored prefix
for the model-dependent sentence: the system blocks are built again on every request round (`query::request::prepare` asks
`ContextBuilder::build` with the round's `inputs.selection`, and `PromptAssembler::build` derives `system_turns` from it
through `facts_system_turns`, the model's mid-conversation system capability, for the `# Harness` sentence). The takeover
switch in `query/src/run.rs` replaces `inputs.selection` before the next `prepare`, so that sentence follows the user's
model without any code. The other model-dependent text lives in the history: the model identity attachment
(`announce::model`) is only compared at the start of a run and after a tool batch, which happens before the switch, so the
user's model would have been introduced one round late. At the switch the loop now asks
`ContextBuilder::model_announcement` (default none; `PromptAssembler` answers `announce::model` for the new selection with
the same incognito gate) and commits the attachment before the next request. Tests:
`a_takeover_announces_the_new_model_before_its_first_request` (query, `run_off_peak_prefix_tests.rs`) and
`the_model_announcement_follows_the_request_model_against_the_history` (context, `lib_tests.rs`).

Provider resolution of a run (state owner: the platform registry; the Host only issues tickets). A run's selection names
the hidden off-peak provider (`account:<family>-offpeak-idle-plan`, `access.mode = "off-peak"`), and `Platform::endpoint`
resolves it from the registry snapshot before it asks the ticket for credentials. The off-peak provider has no plan of its
own (Node `isCodingPlanDerivedMode`), so the account overlay (`platform/src/account.rs`) decides it after the plans, in
one pass: it is entitled when an individual or team Coding Plan of the same family is. Before this it was always
`entitled: false`, the snapshot had no such provider, and the run's first request failed with "model
account:bigmodel-offpeak-idle-plan/GLM-5.2 is not available" (the E2E `conversation-session-offpeak-create-existing-session`,
the first spec that lets a created task run to the end). Divergence kept: Node narrows the entitlement to the plan kind
the App selected (`settings.selections`, `providerFamilyDomain`); the Rust agent reads no App selection (F49), so any
entitled plan of the family counts. Highspeed, the other derived mode, is not changed. Test:
`the_off_peak_provider_follows_a_coding_plan_of_its_family` (platform, `account_tests.rs`).

Credentials of the first ticket. The Host sends the first ticket's request auth with the run's input, as
`modelExecution.requestAuth` (a sibling of `modelExecution.offPeak`: `apiKey`, `headers` with `Authorization`,
`X-Coding-Plan-Api-Key`, the ticket id and the Team identity, and `accountScope`); Node hands it to the run's binding as
`initial.requestAuth` (`OffPeakTicketAuthority`, `this.requestAuth ?? source`). Later tickets arrive with
`replace_ticket` and the same shape. The run's owner (`OffPeakRuns`) keeps it: `PendingRun.request_auth` is read from the
input at admission (`admit_off_peak_run`) and installed when the turn opens the run (`turn_started`); a renewal replaces
it. Before this the first ticket had none, so the first request fell back to the ordinary header source and went without
`X-Coding-Plan-Api-Key` (the E2E checks `hasCodingPlanApiKey` on every captured request). An input without
`requestAuth` keeps the fallback.

Request URL of a run. Off-peak requests post to `{base}/v1/messages` with no query, as Node (the AI SDK sends no
`?beta=true`; the off-peak gateway and its E2E mock match the exact path). Every other Anthropic request keeps
`?beta=true` (upstream's choice). The owner is the endpoint the platform builds: `ModelEndpoint.anthropic_beta_query` is
false when the request carries an off-peak ticket or its provider's `access.mode` is `off-peak`, true otherwise, and the
Anthropic adapter appends the query only when it is true. The final URL is never edited. A renewal retry and the compact
summary of an off-peak turn ask the platform again with the same ticket, so they get the same endpoint. Tests:
`an_off_peak_request_posts_without_the_beta_query` (platform, `lib_tests.rs`) and
`the_messages_url_drops_the_beta_query_only_when_asked` (model, `endpoint.rs`).

Divergences kept: `ticket_released` for the main turn comes when the turn ends, not at the switch.

Divergences kept (earlier layers): the renewal is also shown to the model transport as a `Retrying` notice.

**Background work (layer B, rest).** A run is open while it has work (Node `readWork`, `lifecycle.workChanged`). The
facts are read after every turn edge of the session and every change of its subagent table, never kept as a copy:

| Fact                   | Source                                                                                                                         |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `mainRunning`          | the run's own turn, or `SessionHandle::busy` (a turn, a queued input, a pending interaction: Node `hasActiveOrQueuedTurnWork`) |
| `backgroundRunning`    | `AgentSignals::off_peak_work(session, execution).running`: a live background agent that inherited the execution                |
| `pendingNotifications` | `off_peak_work(...).notifying`: such an agent ended and its notice is not acked (not committed) yet                            |

Event order for a run whose main turn ends with a background agent still running:

```mermaid
sequenceDiagram
  participant T as Run's turn
  participant R as OffPeakRuns (lifecycle)
  participant L as Live (flush, subagent table)
  participant A as Agents (live table, notices)
  participant H as Host
  T->>R: turn_finished: main_ended(outcome), idle round released, still counted as running
  L->>A: off_peak_work(execution), then busy()
  L->>R: apply_work(running, busy=false)
  R-->>H: state_changed waiting_background
  A-->>L: the agent ended, notice waits for its ack
  L->>R: apply_work(notifying)
  Note over R: no event, the state is unchanged
  A-->>L: notice acked (committed), the session starts a turn for it
  L->>R: apply_work(busy=true)
  R-->>H: state_changed running_idle
  L->>R: apply_work(nothing left)
  R-->>H: state_changed completed, ticket_released, completed
```

With no background work the run goes running_idle, completed, ticket_released, completed at the read that follows the
turn's end. The read order is agents first, then `busy`, so a notice committed between the two shows up as a running
turn. Reads are serialised (`OffPeakRuns::refresh_work`), so an older read is never applied after a newer one.

`replace_ticket` is judged by the last read (Node `readWork` at the answer), so a renewal answered while an agent runs
keeps the run open. An unreadable busy answer counts as busy, never as idle.

The renewal's wait state is `waiting_ticket`, sent before `ticket_needed` (`an_expired_ticket_puts_the_run_in_waiting_ticket_until_the_host_answers`).
The transport's `Retrying` notice for a renewal is an extra, not a replacement.

**Background shell commands in the work (as built).** Node tags every runtime task registered while the run is open with
the run's execution (`setOffPeakExecutionId`). Here the shell ledger (the executor, `ShellState.background`) keeps owning
liveness and ack, and the session actor owns one more fact: which of those commands belong to a run
(`off_peak_shells` in `session/src/off_peak_shells.rs`, task id to execution). The tag is written from the ledger itself, so
no tool, executor or wire type changes. When the turn ends and its last adoption fails, the baseline stays and the next
trigger adopts, then drops it. A baseline that stays like this is dropped when any later turn starts (a human input, a
notification turn, a compaction), so a command a later ordinary turn starts is never tagged as that run's; this
under-tags, the same accepted direction as the unknown baseline:

- A turn whose limits carry an execution (the run's own turn, or a notification turn bound to the run, below) reads the
  ledger when it launches: those ids are the baseline, commands that existed before and are not the run's. A failed read
  leaves the baseline unknown, never empty: nothing is adopted until a read works, and that read becomes the baseline (a
  command the run started in between is missed, the user's commands are never tagged).
- Any id in the ledger that is not in the baseline is the run's. The actor adopts such ids when a notice arrives, when the
  turn ends, and whenever the run's work is read, always before it answers. Adoption is the only writer of a tag, and a tag
  is dropped once the ledger no longer lists the command.
- `SessionHandle::off_peak_work` adds the shells to the agents' answer: a tagged command that is still running is
  `running`, one that ended and whose notice is not acked is `notifying` (`Background::background_command` answers `Some`
  with the status exactly while the notice is pending). A ledger or status read that fails counts as running: unknown is
  never idle. The read goes after the agents' and before `busy`, as before.
- Triggers. Besides the turn edges and the subagent table, a `BackgroundWork` event of the session and a stop of a command by
  TaskStop (which sends no notice) mark the run dirty, so a command stopped while the session is idle ends the wait.

Cancel (`offPeakControl` with `cancel`): after the lifecycle accepted it, the Host side calls
`SessionHandle::off_peak_cancel(execution)`. The actor adopts, stops each tagged command without a notice
(`notify_stop: false`, Node's `offPeakCancelled`), removes the run's queued notices from the lane and acks them (an unacked
notice would be redelivered when the session opens again), and remembers the execution as cancelled, so a notice that
arrives later for one of its commands is acked and dropped (Node `enqueueRuntimeCommand` returns for a cancelled source).
`AgentSignals::off_peak_stop` stops the run's background subagents as a user stop of each does; their notices carry the
run's stamp and are dropped the same way. The Host side is `server.rs`: an accepted `cancel` calls
`SessionHandle::off_peak_cancel` after the lifecycle ended the run.

**Notification turns after the run's own turn (as built).** Node stamps a queued `task-notification` or `subagent-message`
with the source task's `offPeakExecutionId`, merges only commands with an equal stamp into one turn, and
`prepareOffPeakTurn` treats such a turn as the run's own (`ownsTurn`) unless the run is terminal or the user's. The session
selection is switched to the run's model for the whole run in Node. Here the session's selection is never written for a
run (one write path); a turn takes the run's model from its limits, so every turn that is not the run's already runs on the
ordinary model, which is what Node's `executionSelection: ordinarySelection` gives its other turns.

- The stamp. A `Waiting` notice gets its execution when it is queued: an agent notice and a subagent message from the
  sending `LiveAgent.off_peak_execution` (`AgentNotice.off_peak_execution`, `AgentSignal::SubagentMessage`), a shell notice
  from the actor's tag. A stall reminder, a peer message, a workflow or dream notice and a monitor event carry none.
- The batch. `Actor::next_active_input` (`lane.rs`) takes the leading notices that have the same stamp as the first one.
  A merge at a tool boundary into a running turn is unchanged: that turn already is what it is.
- The binding. For a batch with a stamp the actor asks `OffPeakPort::bind_notice_turn(session, turn, execution)` before
  it appends `TurnStarted`. `OffPeakRuns::bind_notice_turn` runs in one step under the run's lock: if the run is open and not
  the user's it holds a model round (`retain_idle_model_round`), adds the turn to `run.turns` and answers the run's
  selection; `HostOffPeak` builds the ticket source for the run (it holds no round of its own, the turn's round is the one
  just retained). Otherwise None and the turn is ordinary (Node: terminal or user-owned).
- Several owning turns. The actor binds the next turn right after it appended the previous turn's `TurnFinished`, and the
  Host's pump handles that event later, so the bind can come first. A run therefore keeps the list of turns it owns
  (`run.turns`): `turn_started` and `bind_notice_turn` add to it, `turn_finished` removes its own turn, ends the main side
  with that turn's outcome and releases that turn's round. `main_running` is "some owned turn is open, or the session is busy".
- The turn then runs as the run's own turn does: `TurnLimits::with_off_peak_run(execution, selection)` for its model,
  `QueryRequest.off_peak_ticket` for its ticket (resolved in the same step as the selection, so a takeover cannot land
  between the model and the ticket), `RunScope::user_took_over` for a later takeover. `turn_finished` sees `run.turn`, ends
  the main side with the turn's outcome and releases the round, exactly as for the first turn.

```mermaid
sequenceDiagram
  participant T as Run's own turn
  participant A as Agents (LiveAgent.off_peak_execution)
  participant S as Session actor (lane, tags)
  participant R as OffPeakRuns (run, lifecycle)
  participant Q as Notification turn (query loop)
  T->>R: turn_finished: main_ended, round released, run still counted by work
  A-->>S: agent notice with off_peak_execution = E
  S->>S: lane stamps the notice, batch = equal stamps
  S->>R: bind_notice_turn(session, turn, E), via HostOffPeak
  R->>R: run open and not the user's: retain round, run.turns += turn
  R-->>S: run's selection and ticket source
  S->>Q: request with the run's model and ticket, TurnStarted
  Q->>R: model requests on the ticket
  Q-->>R: turn_finished: main_ended(outcome), round released
  Note over R: Live (the Host's pump) applies the work read after each turn edge and completes the run when nothing is left
```

Cancel also interrupts the run's running foreground turn (Node `stopActiveForegroundExecution`): the actor aborts the
running turn when its limits carry the cancelled execution and the loop has not moved to the user's model
(`Running.taken_over`). A command the run still starts before that abort ends is adopted and stopped at once, because an
adopted command of a cancelled run is stopped (`notify_stop: false`).

Divergences kept: `pendingInputs` is only what `busy` covers. A takeover that the loop has not applied yet (it applies it at
a request round) does not protect the turn from a cancel that lands in between. A monitor's
events (`Waiting::MonitorEvent`) carry no stamp, so a turn they open is ordinary; a command stopped by a path other than
TaskStop (the Monitor tool's own stop) sends no read trigger. A command counts for a run when the turn that started it
has the run's limits (the run's own turn, or a notification turn bound to it) and the command is in the session's own
ledger on the primary machine: a command a subagent started lives in the child session's ledger, a command on a remote
machine in that machine's ledger, and neither is read here (Node counts the child through its task, which the agents
table already counts). A command started by a later turn that the run does not own (for example after a takeover) is not
tagged, where Node tags every task registered while the run is open.

**Scoped renewal, event order (2026-11-27).** The run owns the ticket and its credentials (`OffPeakRuns`); the Host owns the
account token. Each send of a scoped ticket asks the Host first, so a rotated token is never resent.

```mermaid
sequenceDiagram
  participant H as Host
  participant R as Run (OffPeakRuns)
  participant P as Platform.endpoint
  participant T as Transport attempt
  H->>R: replace_ticket {ticketId, requestAuth{apiKey, accountScope}}
  loop every send, including a retry after a non-auth failure
    T->>P: endpoint(ticket)
    P->>R: acquire() -> ticket id + SuppliedAuth{scope}
    P->>H: requestProviderRuntimeHeaders {expectedAccountScope}
    H-->>P: plan token + accountScope
    P->>P: scope differs or token blank -> project_token_scope_invalidated
    P-->>T: endpoint with X-Coding-Plan-Api-Key = fresh token
    T->>T: send
  end
  Note over T,P: a 401 asks once more, and also names rejectedProjectTokenFingerprint (the rejected plan token)
```

A rejected scoped send is judged by its Coding Plan token, not by the ticket's own key (which does not change), as in Node's
`AccountRequestRetry`.

**Review follow-ups (2026-11-17).** The ticket source registers its wait on the run's `changed` notify before it reads
the state (`enable()`), so a change between the read and the wait is not missed. `ticket_needed` is sent by a task of its
own (`LifecycleSink` over the peer), so dropping the attempt mid-send cannot lose the request; an undelivered notification
(the connection is closed) ends the run, and so its attempts, rather than leave them waiting for an answer nobody can give. An ended run (cancelled or completed) stops its attempts as
`ModelError::Cancelled`, not as an authentication failure; the Node code stays the run's state. `replace_ticket` judges
the run by the runtime's facts (`main_running` is "the run's turn is open"), so a renewal answered after its turn ended
completes the run. A renewal still pending when its turn ends waits for the Host's answer, as Node does (Node's binding
release does not clear a pending renewal). A renewal that names `accountScope` keeps it with its credentials
(`SuppliedAuth.account_scope`). Each attempt on such a ticket asks the Host for the account's current token
(`interaction/requestProviderRuntimeHeaders`, `expectedAccountScope` set to the ticket's scope, no rejected
fingerprint), as Node's `refreshOffPeakRequestAuth` does. The answer must carry a non-blank token and the same scope,
otherwise the attempt fails as `project_token_scope_invalidated`. The token replaces the ticket's
`X-Coding-Plan-Api-Key` header (matched without case); the ticket's own key and other headers stay. Without a Host
source the attempt fails as "Off-peak request auth owner is unavailable". A renewal that names `apiKeyId` is accepted and
the id is dropped: in Node it only feeds the endpoint routing port, and the fork's routing edition is direct (it returns
`routed:false` for every request, `apps/zcode-cli/docs/design/v2/model/provider-endpoint-routing.md`), so the id has no
effect there either. If the routing edition is ever pointed back at the gateway table, the id must be threaded to the
transport. A renewal with neither a key nor headers nor a scope installs no credentials, so the ordinary source supplies
them. Session delete, tree erase and the deletion execution end the
removed sessions' runs (their final notifications go to the Host) and drop their flags and admitted inputs
(`off_peak_control::forget_sessions`). An admitted input is taken only by its own session's turn,
and admission checks the runs under the same lock. In the transport, a refusal renews only when its attempt named a
non-empty ticket id; renewals per request are capped at 3 (`MAX_TICKET_RENEWALS`), after which the refusal is the
request's error; each renewal logs `model.attempt.failed` with the refused send's ordinal and the renewal count, never the ticket id
(the off-peak ticket header is a secret header); the model-io send ordinal is `attempt + renewals` (each send distinct),
while the `Retrying` notice keeps its attempt number. A queued
off-peak input whose edit leaves the model unset keeps the run's model.

Subagents: a child is bound to the session's current run at every start, not to the run its parent was in (see
"Subagent binding"). `RunInfo.off_peak_execution` records what the child's start bound, so a nested child's parent run
shows the run it counts for.

Selection: an off-peak input's model travels in its turn limits (`TurnLimits.off_peak_selection`) and becomes that turn's
request selection (`main_request`). `submitted_execution` persists no selection for an off-peak input, so the session's
model, and the next ordinary turn's, is the user's own. Test: `an_off_peak_input_does_not_persist_its_model`.

Policy flip (last): `workspace/updateOffPeakToolPolicy` stores the policy and answers `enabled` as stored (Node
`appRuntimePreferences.offPeakToolEnabled`). A session has the off-peak tools when its
`offPeakToolEnabled` flag is `true` or the policy is on (`OffPeakRuns::tools_enabled`; a recorded `false` never beats a
policy that is on, as in Node); the port refuses a session whose tools are off.

Registration per session: the off-peak tools are not in the base registry. `OffPeakTools` (a registry layer between the
extensions and the deny filter, like `LspTools`) adds OffPeakCreate and OffPeakList to a session's snapshot, and resolves
them in `find_for`, only when `OffPeakPort::tools_enabled(session)` is true and the session's incognito profile keeps
the automation tools (`IncognitoToolGate::hides`, so `automationTools: false` still removes them). Node creates a
session's runtime with `offPeakPort` when the create or resume params carry `offPeakToolEnabled: true` or the workspace
policy is on at that moment, and never changes it afterwards. The layer therefore asks the port once, on the session's
first lookup, and keeps the answer: a later policy flip changes only sessions that ask afterwards. A v4 `createSession`
(also a prepared activation) records `offPeakToolEnabled: true` before the session opens (`commands.rs`
`record_off_peak_flag`); Node forwards only `true` there, so a `false` leaves the session on the policy. Lookups without
a session (`tools`, `find`) never see the tools. Tests: `off_peak_tools_tests.rs` `the_tools_are_offered_per_session`,
`an_incognito_profile_still_hides_the_tools`; `commands_tests.rs` `a_v4_create_records_the_sessions_off_peak_flag`.
Details: `specs/fork-rust-session-context-gaps.md`.

What is blocked: an off-peak run's model requests must carry the ticket (`x-off-peak-ticket-id`, request auth from
`modelExecution.requestAuth`), wait for a ticket when none is held, retry on the ticket-expired code
(`ticket_needed`, then `replace_ticket` resumes the waiting request), and fall back on takeover. Node does this in
`core/src/runtime/off-peak/model-binding.ts` (`OffPeakTicketAuthority.createBinding`, a model wrapper that retries on
`providerErrorCode`) and `lifecycle.ts`.

What exists in zcode-rs: request auth is resolved per provider template in `platform/src/lib.rs` `request_auth`
(`Access::Account` and `Access::ChatGpt` go to the Host's `HeaderSource` with `HeaderRequest { selection, access,
session, rejected_fingerprint }`; everything else uses `credential`). There is no turn-scoped override. The header
source is keyed by session and selection only, so it cannot tell an off-peak attempt from an ordinary one on the same
session. No per-turn model wrapper exists either.

Options:

1. **Per-call override parameter (recommended).** Add `ticket: Option<OffPeakAuthOverride>` to the model request
   (the `request_auth` call site), default `None`. When set, `request_auth` returns the override's headers and key and
   skips the template path. The agent-side authority (wait, replace, retry on the expired code) is a wrapper created
   per off-peak turn, which sets the override on each attempt. Ordinary turns pass `None` and see no change. Cost: a
   new field on the model request type and one early branch in `request_auth`; both are shared-path edits, but each is
   inert for `None`.
2. **Host-resolved ticket.** Extend `HeaderRequest` with a ticket reference and let the Host's header source return
   the ticket headers and wait for a replacement inside `request_auth`. Less agent code, but the wait and the replace
   protocol move into the Host round trip, and the agent's lifecycle state (`ticket_needed`, `replace_ticket`) would
   still need to observe it. Couples the model path to the Host's timing.
3. **Turn-scoped task-local.** Set a task-local override around the turn's model calls and read it in `request_auth`.
   No signature changes, but implicit state crosses the model path, and a subagent or a background task on the same
   task would inherit it. Rejected on that ground.

Recommendation: option 1. It keeps the authority in the agent, as Node does, and changes the shared path only by an
inert optional field. Before coding, confirm: (a) the model request type may gain an optional field, and (b) the
replace/wait state lives in the agent (not the Host).

Independent of this decision, the lifecycle state machine (Node `lifecycle.ts`), the `v4/offPeak/lifecycle`
notifications, `v4/conversation/offPeakControl` (`cancel` and `replace_ticket` route to the matching execution by
`sessionId` and `executionId`), registration (`Extensions.off_peak`, the app-server wiring of `HostOffPeak`,
`offPeakToolEnabled` honoured, incognito and subagent exclusion) could be built first. The policy flip stays last and
waits for the model binding.

## Not ported (stay `-32601`)

- `session/send`: on the automation path it is only the Host's attachment fallback. Node's legacy `session/send`
  lets a local path bypass the attachment ref trust boundary
  ([fork-attachment-ref-trust-boundary.md](fork-attachment-ref-trust-boundary.md)); the Rust agent keeps every input
  on v4 `sendText`, where the boundary holds.
- `session/messages`, `session/events` (app-control, bot topic summaries), `session/stop` (the v4 `stop` command
  covers runs).
- `session/subscribe` + `session/event`: only the best-effort bot delivery of a run result; bots are not ported.

## Acceptance scenarios

Rust tests (protocol-zcode, tools):

1. `session/create` with `persistence:"deferred"` leaves no stored row; the first `sendText` persists it; the
   sessions-index topic shows the session `running` and then `completedSuccess` (and `error` for a failing turn).
2. `session/create` answers the legacy snapshot that validates against `zcodeSessionStateSnapshotSchema` (mode,
   model, thought level as requested); an existing or deleted id is refused.
3. `titleGenerationEnabled:false` produces no title request after the first turn; without it a title request runs.
4. `session/resume` of a stored (cold) session and of a live one answers the snapshot; a missing id is an error.
5. A `sendText` with `automationId` hides CronCreate/CronUpdate/CronDelete and the disallowlisted tools from that turn
   only, offers CronPauseSelf, and the next ordinary turn sees the normal tool list without CronPauseSelf. Its
   `turn.started` fact names the automation and the trigger read from the run id (manual, schedule with
   `scheduledAt`, none for a command that is not the automation's run id); an ordinary turn has none.
6. Desktop session: the tool catalog has Node's five Cron tools and no local cron store; CronCreate sends
   `automation/checkTaskBinding` then `automation/create` with the session's selection, mode, `targetTaskId` and
   workspace; a bound session refuses; a non-`-32601` check failure refuses; `-32601` falls back to `automation/list`;
   success freezes the title and its completed `tool.lifecycle` fact names the created `automationId`. CronPauseSelf sends `automation/pause` with the turn's id.
7. The generated contracts equal Node's (`automation-tools.mts --check`); the CronCreate contract contains the
   `prompt` field description and the model instructions; the Cron tools are not deferred and subagents (forks
   included) do not get them under `node_desktop`; the builtin `/loop` is not offered under the Host's automations.
8. Input checks: each Node refinement of `CronCreateInputSchema` / `CronUpdateInputSchema` refuses its case; a
   restricted turn (automation id, or a disallowlist hiding all three mutation tools) refuses CronCreate/Update/Delete
   before any request; CronPauseSelf without an automation id refuses before any request.

Desktop E2E in the Linux box, on both runtimes (`packages/desktop/test/e2e`):

- `automations/schedule/automations-create-manage`
- `conversation-session/automations/conversation-session-automation-cron-create`, `-cron-relative`,
  `-cron-update`, `-pause-self`, `-run-title-stable`
- slice 3: `conversation-session-offpeak-create`, `-offpeak-create-existing-session`, `-off-peak-invalid-ticket`,
  `automations/off-peak/off-peak-create-manage`

Cross-runtime: an automation created by CronCreate on Node lists and runs ("Run now") on Rust in the same bound
session, and the reverse.
