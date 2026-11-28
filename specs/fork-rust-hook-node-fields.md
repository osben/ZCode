# zcode-rs: Node-only fields of the command hook stdin

Part of the Node-compatible hook stdin in `specs/fork-rust-agent-parity.md` ("Command hook stdin"). That section lists
fields Rust hook events had no data for. This spec closes the ones below. They are built only on the Node-compatible
path (`input::node_compatible`, selected by the app-server's `HookPorts::node_stdin`); the Claude Code input of
zcode-rs, HTTP hooks and prompt hooks are unchanged.

## Node reference

`BaseHookInput` and the per-event inputs in `apps/zcode-cli/packages/contracts/src/hooks/index.ts`. The command hook
stdin is the whole `HookInput` object plus aliases (`createCompatibleHookStdin`), so every field below reaches the
script.

| Field                          | Events                  | Node source                                                                  |
| ------------------------------ | ----------------------- | ---------------------------------------------------------------------------- |
| `traceId`                      | all                     | `traceContext.traceId`, a random uuid from `createTraceId`, one per turn     |
| `turnId`                       | all inside a turn       | `traceContext.turnId ?? deps.turnId`, `turn_<uuid>`; absent outside a turn   |
| `riskLevel`                    | PreToolUse              | `entry.metadata.riskLevel` (`tool/executor/hook-flow.ts`)                    |
| `sideEffectScope`              | PreToolUse              | `entry.metadata.sideEffectScope`                                             |
| `riskLevel`, `sideEffectScope` | PermissionRequest       | the permission decision's capability (`PermissionService.resolveCapability`) |
| `preCompactTokenCount`         | PreCompact, PostCompact | `estimateRuntimeEntryTokens(activeEntries)` (`compact-active.ts`)            |
| `postCompactTokenCount`        | PostCompact             | `getUsageTotalTokens(result.usage)` of the summary request                   |

## Rules

1. Owner: `HookContext::node` (`NodeHookFields`, kernel-api). Call sites fill it, the stdin builder reads it. No other
   code path reads it.
2. `turnId` is the running main turn's id (`turn_<uuid>`, the session actor's `TurnId`). It comes from
   `RunView::turn_id` for tool and Stop events, from `CompactRequest::turn` for compaction events (manual `/compact`
   sets its own turn; auto and reactive compaction read the view), and from the actor's new turn for
   UserPromptSubmit (the id is allocated before the hook event is built; a steer's UserPromptSubmit takes the running
   turn). SessionStart, SessionEnd and the permission Notification carry none: they fire outside a turn. A subagent
   run has no `turn_id` in its view.
3. `traceId` has no Rust counterpart, since zcode-rs keeps no trace context. It is the uuid part of the turn id, so all
   events of one turn share it, as in Node. An event without a turn takes the uuid part of the session id (Node mints
   a fresh root trace there). Both are uuids; the value differs from Node's only in being derived, not random.
4. `riskLevel` is looked up by tool name in a table copied from Node's handlers (`core/src/tool/handlers/*.ts`,
   `side_effect::risk_level`; only tools zcode-rs has are listed). An MCP tool follows `mcp/index.ts`: destructive
   `high`, read-only `low`, else `medium`; the host `node_repl` `js` is `high`. A zcode-rs-only tool has no Node
   handler, so no Node value: it takes what `PermissionService.getRiskLevel` gives an unknown name, by name and not
   by the call (`low` for the names of Node's read-only list, else `medium`). That is a zcode-rs choice.
5. `sideEffectScope` of PreToolUse is the declared scope (`side_effect::declared_scope`: the handler's scope, `network`
   for an MCP tool, `system` for `node_repl` `js`); the key is absent for a name without one. For PermissionRequest a
   missing scope takes `PermissionService.resolveCapability`'s name-based fallback (`none` for Node's read-only list,
   else `workspace`), again a zcode-rs choice for tools Node does not have.
6. `preCompactTokenCount` is the plain estimate over the active history (the same estimate the engine sizes groups
   with), not the usage-anchored count the boundary keeps. `postCompactTokenCount` is the summary request's usage:
   input plus cache creation and read plus output, 0 when the run reported none. PreCompact has only the first.
7. Not changed: PermissionRequest `requestId` and `reason`, Stop `toolCallCount`, UserPromptSubmit
   `attachmentsSummary`, PostToolUse `artifactRefs`, the compact SessionStart `model`, SessionEnd `reason: "close"`.

## Known differences

- Bash: the PermissionRequest input uses the capability resolved for the call, as Node does (`low` and `none` for a
  read-only command such as `pwd`, else `high` and `system`). PreToolUse keeps the static `high` and `system` in both
  (`hook-flow.ts` reads `entry.metadata`). Only Bash resolves a per-call capability in Node.
- zcode-rs-only tools (Task\*, Monitor, ScheduleWakeup and others) have no Node value; see rules 4 and 5.
- `traceId` is derived, not random (rule 3).

## Tests

- `crates/hooks/src/input_tests.rs`: the fields in the Node input, the uuid derivation, and none of them in the Claude
  Code input.
- `crates/kernel-api/src/side_effect_tests.rs`: the risk and scope tables, the MCP rule, the fallbacks.
- `crates/tools/src/pipeline_hook_tests.rs`: PreToolUse and PermissionRequest carry the risk fields under Node hooks
  only.
- `crates/compact/src/hooks_tests.rs`: the token counts and the turn of both compact events.
