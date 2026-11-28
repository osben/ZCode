# zcode-rs: microcompaction (not ported on purpose)

Status: decision needed before any code. The Node feature exists but nothing in the shipped Node product can switch it
on, so Rust matches the product today. This spec records the evidence, Node's rules, and the design to build if the
decision is to port it anyway.

## Evidence: the Node gate has no config source

Node microcompaction runs in `runtime/methods/microcompact.ts` and is gated by `config.compact.microcompact.enabled
=== true` (and `config.compact.enabled !== false`), where `config` is the `AgentRuntime` constructor config
(`runtime/types.ts:156`, `compact?: AutoCompactPolicyConfig`). Nothing sets it outside tests:

- `grep` for `microcompact` in `packages/shared`, `packages/services`, `packages/server`, `packages/desktop` and the
  `bootstrap`, `cli`, `adapters` packages of `apps/zcode-cli` finds only the runtime itself, the contracts, the
  projection of `microcompactThresholdTokens`, and the UI meter. No settings key, protocol field or environment
  variable maps to `compact.microcompact`.
- The app builds `runtimeConfig` from the protocol's create/resume params (`zcodeAgentService.ts`,
  `bootstrap/src/app/create-app.ts`); none of them carries a `compact` object.
- `microcompact_boundary` is written to the session log but no code reads it back (no projection, no resume or
  rewind handling), so it is not visible in history either.

So on Node `microcompactThresholdTokens` is always `null` and no tool result is ever cleared. Rust already sends
`null` (`fork-rust-context-breakdown.md` rule 1) and never clears. The two agree. The earlier note that a user "turns
on `compact.microcompact` in a Node-shared config" does not describe a reachable setting.

## Node rules (for a later port)

`compact/microcompact.ts`, run before each model step (before auto compaction), skipped when the turn is aborted.

- Trigger, in this order: time based when the last assistant completed more than `idleThresholdMinutes` (default 60)
  ago; else token pressure when the estimated tokens are at or above `thresholdTokens` (default
  `min(floor(auto * 0.9), auto - 2000)`, clamped at 0, `auto` being the auto-compact threshold).
- Candidates: tool results of `compactableToolNames` (default Read, Bash, Grep, Glob, WebFetch, WebSearch, Edit,
  Write, ApplyPatch), not errors unless `clearErrorResults`, not already cleared, no image, video or file block.
- Grouping: each assistant message with tool calls opens a group holding the results that follow; a result before any
  group is a group of one.
- Keep the last `max(1, keepRecentToolResults)` groups (default 5); the content of every older candidate becomes
  `[Old tool result content cleared]`.
- Revert if fewer than `minTokenSavings` (default 256) tokens are saved.
- It replaces the in-memory history only. The stored messages keep the full results, so a resume brings them back.

## Design if it is ported

- Pure function in `crates/compact` over `&[Message]` with an injected clock; a `compact.microcompact` settings block
  read at start into `CompactConfig`; the loop calls it before `Compaction::before_request`.
- Clearing must reach the session actor's in-memory `messages` (a new sink call), because `main_request` clones that
  list for each turn; a run-local change would be undone by the next turn and the idle trigger would never fire.
- No idle clock exists: Rust assistant messages carry no completion time. It would need a session-held timestamp set
  when a response completes, seeded on resume from the store.
- `microcompactThresholdTokens` then reports Node's value (`fork-rust-context-breakdown.md` rule 1 changes).
- Size: M. Decision needed: whether to add a setting source that Node does not have, since a Rust-only setting would
  diverge from the Node product it replaces.
