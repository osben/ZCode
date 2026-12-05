# zcode-rs: `session/debug` as Node answers it

Status: user request 2026-11-29, PR #678. Applies to the desktop app-server (`spec.node_desktop`). The TUI and `-p` have no Host
and no Developer Tools pane, so they keep no debug records.

Before, zcode-rs answered `session/debug` with an empty snapshot for every session id
(`{sessionId, rounds: [], networkEntries: [], cache: null}`). The Developer Tools pane, the status panel's throughput
cell showed nothing on the Rust agent.

After, zcode-rs keeps one debug record per open session and one per recent subagent child, fed from the completed model
requests it already announces, and answers `session/debug` with the snapshot Node builds from the same requests. The
arithmetic (rounds, cache hit rate, tokens per second, limits, dedupe) is Node's, replayed from goldens written by Node's
own code.

Node's code is the source of truth:

- `apps/zcode-cli/packages/bootstrap/src/zcode-protocol/session-debug.ts`: `observeSessionDebug`,
  `observeDetachedChildSessionDebug`, `readDetachedChildSessionDebug`, `applySessionDebugEvent` (not exported),
  `readSessionDebug`, `querySessionDebug`, `emptySnapshot`.
- `bootstrap/src/zcode-protocol/server-operations.ts` `onSessionEvent` (the call sites) and `server.ts` (the method).
- `packages/shared/src/session-debug.ts`: `SESSION_DEBUG_LIMITS`, `sessionDebugParamsSchema`,
  `sessionDebugSnapshotSchema`, `calculateOutputTps`; `packages/shared/src/zcode-network-debug-status.ts`.
- Consumers: `packages/ui/src/hooks/useSessionDebug.ts` (polls every second), `DeveloperToolsPane.tsx`,
  `hooks/useSessionThroughput.ts` (the status panel and the Agents row; `specs/session-token-throughput.md`), and the
  services layer parse in `zcodeAgentService.ts` (`readSessionDebug`, strict schema: one unknown key fails the read).

## 1. What Node keeps

Node feeds only `ModelNetworkStatus` session events into the record, nothing else. One record per active session record
(a `WeakMap`, so it goes with the record) and one per detached subagent child (a process-wide FIFO of 16).

An event becomes a network entry when `zcodeTaskNetworkDebugStatusFromPayload` accepts its type (`model_request_started`,
`model_request_completed`, `model_request_failed`, `model_retry_scheduled`, `model_stream_stalled`). The entry keeps the
request's identity, attempt, timings, status code, a bounded copy of the already redacted headers and message, never a
request or response body. Only a `model_request_completed` whose query source is `main_turn` also makes a round and
moves the cache totals.

Limits (`SESSION_DEBUG_LIMITS` and `session-debug.ts`): 200 rounds, 100 network entries, 2000 remembered keys per set
(oldest dropped first), 32 headers of 512 characters, 2048 characters of message, 16 detached children.

## 2. Rules

D1. **One owner per record, one writer.**

- A main session's record is owned by its `Live` (state next to the telemetry). It is created with the `Live`, written
  only from the `KernelEvent::ModelRequestCompleted` and `KernelEvent::ModelNotice` arms of the session event handler, and dropped with the `Live` (a
  session close). Nothing else writes it.
- A subagent child's record is owned by the process-wide `ChildDebug` of the `Context`: a FIFO of 16 children, keyed by
  the child session id. It is written only by `ChildRuns::item` reading a live `ChildLive::ModelRequestCompleted` or a `ChildLive::Event` notice through
  the parent `Live` (a replayed request is skipped there already, so a replay never doubles a round). A child that is not
  among the last 16 is forgotten, a child already in the FIFO keeps its place when it is observed again (Node's `Map`
  insertion order). It is not dropped when the child ends: the open pane and the running row read it after the run.
- A `Live` opened on a child session id (the child pane) gets its own, always empty record: it receives no model events.

D2. **Event order.** The record is written when the request's usage row is stored and `ModelRequestCompleted` is appended,
the same moment as the `v4/telemetry/model-request-metrics` notification, in the session's pump task, under the `Live`'s
state lock. The query reads under the same lock. No timer and no second event: the order is the kernel's.

```
Actor.announce_completed(call)  --  log.append(KernelEvent::ModelRequestCompleted)
   |
   v   session pump task (Live::observe, state lock)
 telemetry.model_request_metrics(call)  ---> v4/telemetry/model-request-metrics
 debug.observe(call, traceId, queryId)  ---> main record (rounds, entries, cache)

child run feed -- ChildLive::ModelRequestCompleted (live, not replayed)
   |
   v   parent Live::child_event -> ChildRuns::item
 Context.child_debug.observe(childId, call, traceId)  ---> child FIFO (16)

Host --> session/debug {sessionId}
   |
   v   Live is open and has records?  yes -> its snapshot
       child FIFO has the id?          yes -> that snapshot
       Live is open?                   yes -> empty snapshot
       otherwise                       -> -32004 sessionUnavailable
```

D3. **Query.** `session/debug` takes `{sessionId}`, strict: another key, a missing, empty or non-string id is `-32602`.
It never opens a stored session (the UI polls it every second): it reads the open `Live` through `bridge.get`. The order
of the diagram is Node's (`querySessionDebug`): the open record first, then the detached child, then `sessionUnavailable`
(`-32004`, `Session not found: <id>`). An open session with no record yet is an empty snapshot, as Node's
`emptySnapshot`. Before this change Rust answered an empty snapshot for an unknown id too; Node errors, so now Rust errors.
A `Live` on a child session id has no records, so it falls through to the child FIFO and is not answered empty while the
FIFO has the child.

D4. **What a completed request becomes.** Rust has one fact per completed request: `ModelCall` (identity, source, times,
usage, retries). Per call:

- Dedupe: a call whose key (its message id, the request id) was already recorded is ignored whole (Node dedupes the event
  id, then the request id for rounds; Rust has one id for both). The key set is bounded to 2000, oldest dropped first.
- A retry or stall notice (`ModelNotice::Retrying`, `ModelNotice::Stalled`) is one more entry, in order with the
  requests, numbered `notice-<n>` per record. The notice reaches the record on the same event paths as the completed
  request: `KernelEvent::ModelNotice` in `Live::observe` for a main session, the child run feed's
  `ChildLive::Event(QueryEvent::ModelNotice)` through `ChildRuns::item` for a child (the same item path as the child's
  telemetry facts). The transport's `Resumed` and `FirstContent` notices are not entries. Fields: see K1.
- One network entry, always, for every completed request, whatever its query source (a title, a compaction or a side request has an entry too):
  `eventKey` and `requestId` are the message id, `traceId` the turn id of the current turn (empty when no turn is known),
  `recordedAt` the completion time in ms and `timestamp` the same instant as ISO 8601 UTC with milliseconds, `statusType`
  `model_request_completed`, `providerId` and `modelId` of the call's selection, `querySource` the request name
  (`main_turn`, `subagent`, `compact`, a side name), `queryId` the command id of the turn for a main-thread call of a main
  session (as the metrics notification), `attempt` the retries plus one, `durationMs` completion minus start, headers
  `{}` with counts `0`. Nothing else: see known differences.
- A round and the cache totals only when the call is a main thread request (`QuerySource::MainThread`, Node's
  `querySource === "main_turn"`). A subagent child's own requests carry `subagent` in Node (`querySourceForTask` in core
  `runtime/methods/turn-model-step-usage.ts`, which becomes the status event's query source), so a child's record has
  entries and never a round or cache totals, in Node and here. The Agents row therefore has no child tokens per second in
  either agent; the code comment of `observeDetachedChildSessionDebug` says otherwise, the code decides.
- Round arithmetic is Node's: `inputTokens` is the total input including the cache (`input + cache write + cache read`),
  `cachedInputTokens` the cache read, `cachedWriteInputTokens` the cache write, `totalTokens` input plus output,
  `reasoningTokens` absent (Rust keeps no reasoning count). `hitRate` is `cacheRead / input` when input is above 0,
  else `null`. The generation time is the duration minus the time to first content when the duration is the larger and
  both are known, else `null`; `tokensPerSecond` is `output * 1000 / generation` when the generation time is above 0
  (`calculateOutputTps`, kernel-api `output_tps`), else `null`. A call without usage has every token field absent, no
  rate, and marks the cache totals as unknown for good: their `hitRate` stays `null`, as Node.
- `requestIndex` counts the main rounds recorded so far (it keeps counting after the 200 round trim). The `cache` object
  is `null` until the first main round, then `{hitRateRequestCount, totalInputTokens, totalCacheReadTokens, hitRate}`.
- Trims: the newest 200 rounds and the newest 100 entries.

D4a. **First content time.** `timeToFirstContentMs` of the metrics notification and the round's generation time start at the
first content frame the wire delivered, as Node stamps it (`streamTiming.firstContentAt` in `model-execution.ts`, "before any
content buffering"), not at the moment the transport releases the event. The transport holds a tool call's start and
argument deltas until the block ends (the retry boundary, provider-errors.md section 3.2), so a tool call that starts at 2 s
and ends at 5 s used to be stamped at 5 s. The transport sends `ModelNotice::FirstContent` when the frame is decoded, once
per response; the main loop reads the clock on it and does not forward it.

- The stamp belongs to the attempt that produced the response: a notice replaces the stamp, so a resent attempt (a retry, a
  silent idle resend, a failover) stamps its own first content, as Node resolves its timing per attempt.
- What counts is Node's `providerSseFrameHasContent`, as far as the decoded event shows it (`ModelEvent::starts_content`):
  a non-empty text, reasoning or tool argument delta (Anthropic `partial_json`, chat `function.arguments`); a block start
  that already holds non-empty text or reasoning, or a tool call with a non-empty input object. A tool call's start with
  an empty input and an empty first argument delta are not content (a tool call counts at its first non-empty argument).
- Not matched (the decoders hide the frame): (a) the OpenAI Responses decoder takes a call's arguments from
  `response.output_item.done` and emits no event for `function_call_arguments.delta`, so a Responses tool call is noticed
  when the call is done, not at its first argument delta; text and reasoning deltas are streamed and match. (b) The
  Anthropic decoder starts text, reasoning and tool blocks empty and drops any content the start frame carries, so such a
  start frame (real streams send them empty) is not seen. The old stamp at the event stays as the fallback for a model port
  that sends no notice (ACP, test doubles).

D5. **No credentials, no bodies.** The record is built from numbers, ids and names only. There is no request or response
data in `ModelCall`, so no header or body can reach the snapshot; the header maps are always empty. A future source of
headers must redact as Node's adapter does before it reaches the record, and is a spec change first.

D6. **Strict shape.** The reply carries exactly the keys of `sessionDebugSnapshotSchema` (strict at every level). An
absent optional value is an absent key, never `null` or a made-up value.

D7. **Forgetting.** A main record goes with its `Live`. The child FIFO is bounded. Nothing is persisted: a restart or a
cold resume starts with empty records, as Node (its records are in memory).

## 3. Known differences (kept on purpose)

K1. Entries only for completed requests, retries and stalls. The kernel announces nothing when a request starts or fails, so
there are no `model_request_started` or `model_request_failed` entries, and no `statusCode`, `reason` or `retryable`.
A retry entry has `maxAttempts` = `max_retries` + 1: attempts run from 1 and `Retry::backoff` stops when the attempt exceeds `max_retries`,
so that is the total Node's field counts (Rust has no unbounded budget, so Node's 0 sentinel never occurs). A retry notice has no request id (`requestId` absent), no `statusCode` and no retry reason; its `message` is the error text cut to 2048 characters. A
stall notice has no `attempt`, `idleMs`, `timeoutMs` or `message`: its `retry_in_ms` is the time left before the watchdog
aborts, which is neither. A notice carries the identity of the request in flight: the session's model, `main_turn` (a
main session) or `subagent` (a child), and the turn's trace and command. A main session labels every notice `main_turn`,
because the notice does not say which request it came from. Rounds are not affected.

K2. No headers. Rust keeps no request or response headers, so the header lists are empty and their counts 0 (the pane
shows its "no headers" label). `baseURL`, `providerKind`, `transport` are absent, and `maxAttempts` on a completed request: the call does not carry
them, and the UI shows `-` for the attempt ratio, which needs `maxAttempts`.

K3. The cache read cannot be told from "not reported". Node marks the totals unknown when a provider omits the cache
count; Rust's usage always holds a number (0 when the provider reports none), so a provider without cache reporting shows
a hit rate of 0 instead of `null` in a request that had usage. A request without usage is unknown in both.

K4. `traceId` is the Rust turn id (Node's trace id is a different identifier); `eventKey` is the message id, not an event
id. Neither is shown by the pane (`requestId` is).

K5. `reasoningTokens` is absent (Rust has no reasoning count); the pane shows `-`.

K6. The Rust child record is written only from the parent's live feed of the child run. A child that ran before the parent
`Live` opened, or whose run was replayed, has no record (Node's child record is written as the child's events happen, in
the same process).

## 4. Acceptance

A1. A completed main request on an open session: the snapshot has one round and one entry, `cache` holds its totals, the
tokens per second is the output over the generation time (the desktop E2E DBG01 case: first output at 2 s, end at 5 s,
120 output tokens: 40).
A2. The same sequence as Node (requests and notices), replayed from `packages/rust-cli/crates/protocol-zcode/tests/golden/session-debug.json`
(written by `scripts/rust-cli/session-debug-goldens.ts` from Node's `observeSessionDebug`, `readSessionDebug`,
`observeDetachedChildSessionDebug` and `readDetachedChildSessionDebug`): duplicate request id, a side request (entry,
no round), a request without usage then one with usage, no first content, first content at the end, zero input, 205
rounds and 105 entries (the trims, `requestIndex` past 200), a child's requests (entries, no round), a 17th child evicting
the first, a child observed again keeping its place, retry and stall notices of a session and of a child (message cut at 2048).
Snapshots are equal.
A6. A tool call whose first non-empty argument arrives at 2 s and whose block ends at 5 s is noticed at 2 s by the transport (a
real read on a paused clock) on the Anthropic and chat wires, not at its start or an empty first delta; the main loop
stamps the first content at that notice, and a resent attempt stamps its own.
A3. `session/debug` on an unopened id is `-32004`; with an extra key `-32602`; on an open session without records an empty
snapshot; on an open child pane session with a FIFO record, that record.
A4. A replayed child request does not make a round. A closed session's record is gone when the session opens again.
A5. The reply parses with the strict schema (no extra key, absent values absent).

## 5. Verification

- `pnpm exec tsx scripts/rust-cli/session-debug-goldens.ts` (header lists the one-time build) then
  `cargo test -p rust-cli-protocol-zcode session_debug`.
- Desktop E2E that reads the snapshot (run in the Linux box, never on the Mac): `conversation-session-developer-tools`
  (DBG01, `packages/desktop/test/e2e/conversation-session/smoke/conversation-session-developer-tools.test.ts`).
