# Rust: workspace model calls (identity, usage row) and the off-peak pending renewal

Two parity gaps found by the Rust gap audit. Node sources are in `apps/zcode-cli/packages`. This file does not edit
`specs/fork-rust-agent-parity.md`; its "Workspace model calls" paragraph "Not ported" is stale for the items below.

## 1. Workspace model calls

Calls: `workspace/generateText` and `provider/testModelConnectivity` (Rust `protocol-zcode` `fork/workspace_model.rs`).

### Node behavior (read from source)

- `bootstrap/src/zcode-protocol/server-operations.ts` `generateWorkspaceText`: finds the first open session record with
  `record.workspace.workspaceKey === params.workspace.workspaceKey` and runs on that session's app. Only when none is
  open does it build a temporary app (`createWorkspaceZCodeApp`, fresh session id, `createSessionEventStore("workspace-generate-text")`).
  `testProviderModelConnectivity` does the same lookup.
- The key is `workspaceIdentity?.trim() || workspacePath` (AGENTS.md "Workspace Identity"); the wire ref is
  `{workspacePath, workspaceIdentity?, remoteSessionId?, workspaceKey}` (`zcodeWorkspaceRefSchema`, strict).
- The credential request of an account model (`provider-runtime-headers.ts`) carries that whole ref, and the cancel
  notice carries it too. Node names the open session's id there when one is open, else the temporary runtime's id.
- Usage row: `core/src/runtime/methods/workspace-generate-text.ts` calls `recordModelUsageFact` for `generateText` only
  (the probe, `testModelConnectivity`, writes none). It writes `model_usage` through `usageStoreFor(runtime)`:
  - `session_id` = the runtime's session id; `turn_id` = none; `query_source` = the trimmed `querySource`
    (`workspace_generate_text` when blank); `provider_id`, `model_id`, `variant` (reasoning level) of the bound model;
    `agent` `zcode-agent`; `mode` and `task_type` of the runtime config; `status` `completed`; on a thrown error the
    `.catch` always writes `status: "error"` (an abort or the 60 s timeout included, so `cancelled_by_user` is 0);
    token columns from the normalized usage; `retry_count` from the retry events.
  - `model_usage.session_id` references `session(id)` and the runner sets `foreign_keys = on`
    (`migration-runner.ts:116`). The temporary runtime never persists a session row: `generateWorkspaceTextImpl` only
    appends events to its own event store, and `ensureSessionPersisted` runs from turns, rewind, compact, dream and
    `/goal` only. Its insert therefore fails the foreign key and `recordModelUsageFact` swallows it
    (`usage.model.write.failed`). A prewarmed (draft) open session has no row either. Net effect: Node stores a row
    only when an open, persisted session of the workspace exists, under that session's id. (Read from source, not run.)
- Telemetry: `agentTelemetry.detached({executionKind: "foreground", operation: "workspace_git_commit_message" |
"workspace_generate_text", targetKind: "workspace", trigger: "user"})`. This is the agent-trace `detached_operation`
  span (`telemetry/src/agent-trace-runtime.ts`), not a Host fact: no `v4/telemetry/event` is sent.

### Rust before

- The credential request named the workspace as `{workspacePath, workspaceKey: workspacePath}`: a remote workspace lost
  `workspaceIdentity`, `remoteSessionId` and its real key.
- No `model_usage` row.

### Rust after

1. **Workspace ref.** `workspace/generateText` and `provider/testModelConnectivity` build the requester ref from
   `params.workspace`: `workspacePath` (required), `workspaceIdentity` (trimmed, dropped when blank), `remoteSessionId`,
   and `workspaceKey` (the given one, else `workspaceIdentity?.trim() || workspacePath`). The synthetic requester session
   is registered with that whole ref (`Context::register_requester`), so the `interaction/requestProviderRuntimeHeaders`
   request and its cancel notice carry it unchanged. Open sessions keep their path-only registration.
2. **Usage row** (`generateText` only, not the probe). The row goes to the open session of the workspace: the session
   listed under the identity key in the live session bridge (smallest id when several, as `workspace_config` picks; a
   closed session has left the bridge), through `Kernel::record_side_model_call` (the session actor's `RecordModelCall`, its own batch, no turn).
   - Skipped when no session is open, and when the store still holds the session as a draft (`StoreQueries::is_draft`):
     Node's insert fails the foreign key in both cases, and a Rust write would store a draft that Node never stores.
     A cold stored session is not opened for a row.
   - Columns: `query_source` is `SideSource::node_name` of the call's source (`git_commit_message`,
     `input_prediction`, otherwise `workspace_generate_text`); the selection, reasoning level, agent and mode follow the
     store's usual `ModelCalled` mapping.
   - Status: `completed` on a finished stream; every failure is `error`, a cancel and the 60 s timeout too (Node's
     `.catch`), with the model error kept when the port gave one (`ModelError::Cancelled` for a cancel).
   - The row is anchored to no turn: `ModelCall.no_turn` makes the store write no `turn_id` and no
     `parent_user_message_id` (without it the store infers the session's latest user turn). Additive field, no schema
     change.
   - A failure, cancel or timeout after partial output keeps the usage of the stream start and the first token time
     (Node reads the first token from the streamed events and the usage of a failed request from its network event); the
     stop reason and tool count only for an answered call.
   - `retry_count` counts the port's retry notices; `first_token_at` is the first non-empty text or reasoning delta.
3. A failed row write only logs a warning (usage is an observation, as in Node); the call's answer is unchanged.

### Not ported, with reasons

- **Operation telemetry** (`workspace_generate_text`, `workspace_git_commit_message`): Node's is an OpenTelemetry-style
  agent-trace span. Rust has no agent-trace exporter for any operation (a search of `packages/rust-cli` finds no
  `detached_operation` or tracing exporter), and the Host's `v4/telemetry/event` schema is strict, so inventing a fact would
  be dropped. Not portable without that subsystem. Open.
- **Credential request session id**: Node names the open session's id when one is open; Rust names the synthetic
  requester. The Host resolves credentials by workspace and provider, so no behavior depends on the id. Kept.
- **Local credential failure text** ("Provider authentication failed."): unchanged, still open from the parity spec.
- **Input prediction rows**: Node writes a row for `input_prediction` under the session's own app. Rust's input
  prediction (`fork/input_prediction.rs`) is a separate path with its own requester and writes none. Not done here.
- Node's temporary-runtime row is never stored (foreign key), so there is nothing to port for a workspace with no open
  session.

### Acceptance

(1) With an open persisted session of `/w`, `generateText` stores one row under that session with `git_commit_message`
and the call's tokens. (2) A draft session, no open session, and the probe store none. (3) A failed call and a cancel
store `error` rows. (4) A remote `params.workspace` reaches the credential request unchanged. (5) `workspace_of` of
the requester still answers the path.

## 2. Off-peak: pending renewal after a timed-out run-bound request

### Question

A run-bound request (title or child) gets an expiry refusal after the main turn, then times out. `pending_renewal`
stays set, so `work_changed` does not complete the run and it stays `waiting_ticket`.

### Node behavior (read from source)

`core/src/runtime/off-peak/lifecycle.ts`:

- `pendingRenewal` is set by `ticketExpired` and cleared only by `replaceTicket` (:140), `takeOver` (:185) and
  `cancel` (:194). Rust matches: `replace_ticket`, `take_over` (`off_peak_lifecycle.rs` :128) and `cancel` (:258).
- `waitForTicket(signal)` on abort only removes its waiter (`cleanup`); it does not touch `pendingRenewal`. An aborted or
  timed-out request therefore leaves it set, and `workChanged` keeps `waiting_ticket` because of the
  `this.pendingRenewal === undefined` condition (:95).
- `model-binding.ts` `release()` only drops the round lease; it does not clear the renewal. `specs/fork-rust-automations.md`
  already records this ("Node's binding release does not clear a pending renewal").
- The Host (`packages/services/src/session/offPeakResidentExecutions.ts`) keeps `run.renewalId` until the answer, the
  takeover or a terminal event; it has no renewal timeout (the comment in `offPeakTaskService.ts` ~760 says a running run
  is closed by the CLI's `ticket_needed`).

### Decision

Node has the same behavior, so no code changes. It is a shared limitation: a renewal the Host never answers keeps the
run in `waiting_ticket` until the user takes over, the run is cancelled, or the Host answers. If the user wants it
bounded, that is a deliberate difference from Node and needs its own decision.
