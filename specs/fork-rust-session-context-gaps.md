# zcode-rs session and context gaps against Node

Small gaps found while closing the v4 rounds. Each item names the Node source, the Rust owner and the test. Node is the
oracle.

## 1. Legacy Gen UI tail in stored user messages

Node: `normalizeGenUiInput` (`apps/zcode-cli/packages/core/src/agent/message-history.ts`). Old App records spliced the
page state into the body as `\n\n<untrusted_gen_ui_state>\n{JSON}\n</untrusted_gen_ui_state>` at the very end. Node cuts
that tail where it builds rows and queue items, but only when the input's intent has no `genUiContext`, and only when
the JSON is a valid `genUiModelContextSchema` array. A tail that is not valid JSON, or whose entries break the schema,
stays in the text (a user's own example is not deleted). The regex is lazy and anchored at the end:
`/\n\n<untrusted_gen_ui_state>\n([^]*?)\n<\/untrusted_gen_ui_state>\s*$/u`.

Rust owner: `kernel-api/src/gen_ui_context.rs` `strip_legacy_tail` (the leftmost opening whose body fits before the
closing at the end; escaped lone surrogates are accepted as in `JSON.parse`; trailing white space is the JS `\s` set; the schema is the strict `{path, state}` entries, both keys required (zod 4 refuses a missing `state`), at most
100, then the path and size rules of `validate`). `protocol-zcode/src/projection/rows.rs` applies it to the text of a
stored human user message when its intent has no `genUiContext`, so a cold or live row shows the typed text.

Not changed: the model request. Node does not rewrite the stored body for the model either; the text the model read is
whatever was stored.

Tests: `kernel-api/src/gen_ui_context_tests.rs` (valid tail, trailing space, empty array, tail not at the end, broken
JSON, schema failures, two openings, no tail); `projection_tests.rs` `a_user_row_hides_the_legacy_gen_ui_tail`.

## 4. Off-peak tools per session

See `specs/fork-rust-automations.md` ("Registration per session"). The tools are no longer in the base registry; the
`OffPeakTools` layer (`tools/src/off_peak_tools.rs`, built in `runtime/src/assemble.rs` `query_parts`) offers them to a
session when the port enables them for it and its incognito profile keeps the automation tools. The port's answer is
read once per session, on its first lookup, like Node's `offPeakPort` that is fixed when the runtime is created. A session close (`SessionScoped::released`, also the unload of `session/lifecycle/stop`) drops the entry, so a session resumed afterwards with `offPeakToolEnabled: true` decides again.

Owners and event order:

- The session flag and the workspace policy are owned by `OffPeakRuns` (`off_peak_control.rs`, another track). The
  flag is written by the create path (v4 `createSession` and legacy `session/create` / `session/resume`); the policy
  by `workspace/updateOffPeakToolPolicy`.
- `OffPeakTools` owns the per-session decision. It reads the port once and never writes the flag.
- The incognito profile is read on every lookup (it is fixed for the session too).

```mermaid
sequenceDiagram
    participant H as Host
    participant C as create path (commands.rs)
    participant R as OffPeakRuns (flag, policy)
    participant L as OffPeakTools layer
    participant Q as query loop
    H->>R: updateOffPeakToolPolicy(enabled)
    H->>C: createSession {offPeakToolEnabled: true}
    C->>R: set_session_enabled(session, true)
    C-->>H: session opens
    Q->>L: snapshot(session) (first lookup)
    L->>R: tools_enabled(session) (asked once, kept)
    L-->>Q: tools if enabled and not hidden by incognito
    H->>R: updateOffPeakToolPolicy(false)
    Q->>L: find_for(session, OffPeakCreate)
    L-->>Q: the kept answer, same as the snapshot
```

Tests: `off_peak_tools_tests.rs` `the_tools_are_offered_per_session` (including a policy flip after the first lookup),
`an_incognito_profile_still_hides_the_tools`, `a_resumed_session_decides_again`; `commands_tests.rs` `a_v4_create_records_the_sessions_off_peak_flag`.

`OffPeakRuns::tools_enabled` follows Node: the port is enabled when the recorded session flag is `true` or the workspace
policy is on, so a recorded `false` never beats a policy that is on. Test: `off_peak_control_tests.rs`
`the_tools_follow_the_session_flag_and_fall_back_to_the_policy`.

Not ported in this round, with the reason:

- 2. The `Execution worktree` system section. The session actor keeps only a boolean (`execution_worktree`). The
     sentence needs the parent workspace, the branch and the missing state at render time, and those are recorded at four
     places (create, prepared activation, cold open, forks and children). It needs a per-session registry like the
     incognito profiles plus a stat of the worktree root. Left for its own change.
- 3. `traceId`, `turnId` and `riskLevel` on tool hook input. Rust has no per-turn trace id on the hook path, and Node's
     `riskLevel` comes from each tool's metadata (PreToolUse) and from the permission decision (PermissionRequest), which
     Rust does not compute. It needs a product decision on the trace id and a table of risk levels.

## 5. Compact summary: stream first, one non-streaming replay

Node: `runCompactSummaryModelRequest` and `handleCompactSummaryStreamFailure` (`core/runtime/methods/compact-summary-model-request.ts`).
The summary request streams first. When the stream fails before any content block finished, the deltas are dropped and the
request is sent once more through `generateText` (no `stream` key). Node rethrows instead (the original error stands):
cancellation, a context overflow, oversized media, and a setup failure (`isCompactSummarySetupFailure`). The phase comes from
`classifyStreamFailurePhase` (`adapters/src/model/runner-stream.ts`), which compact asks for with
`preserveProviderStreamBoundaries`:

| Phase of the failed leg                                                                     | Replay                                                                                                                                                                              |
| ------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `response_body` (2xx opened, or an error chunk)                                             | yes, whatever the error class                                                                                                                                                       |
| `request_setup` with a non-2xx HTTP status                                                  | only for 404                                                                                                                                                                        |
| `request_setup` with no status (before the request was sent: endpoint refresh, local error) | no                                                                                                                                                                                  |
| unknown (the request went out, no response: network)                                        | yes, unless the error is a setup code (invalid request, unsupported). A credential failure (`Authentication`) is replayed: Node's `ModelRequestAuthMissing` is not in its setup set |

E2E gate: `conversation-session-compact-stream-fallback`. Its first leg is a 404 `invalid_request_error` (a 404 so the adapter
does not retry it); the second request must carry no `stream: true` and gets the 200 reply.

Rust owner: `query/src/respond.rs` `respond`. For `QuerySource::Compact` it puts a `FailureProbe`
(`kernel-api/src/failure_probe.rs`, on `RequestOptions`, never serialized) on the request. The transport (`model/src/transport/mod.rs`
`Connect::attempt`) resets it to `SetupNoStatus` at the start of every attempt, so an earlier attempt's phase never survives, and then writes: `Body` when a 2xx response opened, `Setup {status}` for a non-2xx answer,
`Unknown` for a failure after the request went out with no response. After a failed streaming leg, `replayable(error, phase)` applies the table above and
refuses cancellation, prompt-too-long, request-too-large and attachment-too-large errors; `Assembler::has_finished_block` must be
false. Then it logs `compact.summary.stream_to_non_stream_fallback` and streams again with `RequestOptions::non_streaming` set
and no probe. One replay only; the replay is not metered separately.

Wire: with `non_streaming` the Anthropic, Chat and Responses encoders leave out `stream` (and `stream_options` on Chat). The
reply is a whole JSON body, which the transport reads through `StreamDecoder::whole` when no SSE frame arrives. All three
decoders implement it by feeding the body through their own stream handlers: Anthropic a `message`, Chat a `chat.completion`
(its `message` becomes the one chunk's `delta`, then the end), Responses a `response` object (created, each output item added
and done, then completed). An error body (Chat `error`, Responses `status: failed`) goes through the stream's error
classification; other JSON stays a truncated stream. Before: the Chat and Responses decoders answered `Ok(false)`, so a replay
on GLM or OpenAI would have ended with a protocol error replacing the original one.

Tests: `query/src/respond_compact_fallback_tests.rs` (the table, replay once, second failure surfaces, no replay after a
finished block, none for prompt-too-long, main requests never replayed); `model` encoder tests
`a_non_streaming_request_sends_no_stream_key` and `a_non_streaming_request_sends_neither_stream_key`; decoder tests
`a_whole_chat_completion_decodes_like_its_stream` and `a_whole_response_decodes_like_its_stream` (the whole body gives the same
events as the equivalent stream) plus the error and not-a-response cases.

Known differences (kept):

- A 401 whose credential renewal fails inside `Connect::fail` leaves the phase at `Setup {401}`. It is refused, like Node's `request_setup` rejection.
- A failure while waiting for admission is written as `SetupNoStatus` and is refused.
- A local encode error happens before any attempt, so the probe stays `Unknown`; the InvalidRequest and Unsupported rule refuses it, which gives the same result as Node.
