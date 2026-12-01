# zcode-rs: blocked prompts and the Node-only hook inputs

Part of the Node-compatible hook stdin in `specs/fork-rust-agent-parity.md` ("Command hook stdin") and
`specs/fork-rust-hook-node-fields.md`. Two items from the Rust gap audit's hooks rows. Status: built.

## 1. A prompt blocked by UserPromptSubmit and the post-turn goal steps

What Node does, from the source in this repo:

- Turn outcome. `core/src/runtime/methods/turn.ts` (the `user_prompt_hooks` phase): with `preventContinuation` the turn
  completes with `resultType: "success"` (`TurnComplete`, `tokenCount: 0`, `toolCallCount: 0`, response = the hook's
  stop reason or `Prompt blocked by UserPromptSubmit hook.`), writes the usage fact with status `completed`, bumps
  `turnNumber`, settles the target accounting and returns a normal `TurnResult`. Nothing is thrown.
- Persisted. `TurnStarted` is already appended (the prompt is shown), but the prompt is not added to the message
  history and the model is not called. The hook run events are reported as usual.
- Desktop. The projection shows the prompt row, the hook details and the banner from `HookRunBlocked`; the turn header
  is `completed`. Rust already does this (`fork-rust-agent-parity.md`, "Hook invocation rows and the blocked-prompt
  banner", rule 6).
- Goal steps. The post-turn goal loop (`runPostCommandActiveTargetLoop`, verification then continuation) runs only for a
  `prompt` runtime command whose options carry `continueActiveTargetAfterTurn`, and for task-notification batches
  (`core/src/runtime/methods/runtime-command-queue.ts`). Only `runPromptTurn` in `bootstrap/src/app/input-facade.ts`
  sets the option (the CLI and legacy `submitPrompt` path). The desktop v4 prompt path is
  `zcode-protocol-v4/commands/prompt-turn.ts` -> `app.sendInput` -> `runtime.admitPrompt`
  (`core/src/runtime/methods/prompt-admission.ts`), whose command options never include the flag, and a queue drain
  builds its commands the same way. The desktop starts goal continuation only from `/goal` set and resume
  (`goal-compact.ts` `continueGoalAfterChange` -> `continueActiveTarget`, verify off for the first step). So after a
  blocked desktop prompt no goal verification or continuation runs.

Rust before: the blocked turn finished as `Success`, and `turn.rs` then ran `continue_goal_after_set` and
`verify_goal_after_turn`, so an active `/goal` was verified (and possibly continued) after a blocked prompt.

Rust now: the turn still finishes as `TurnOutcome::Success` (header, queue, extraction rules unchanged). The session
actor marks the running turn when the sink reports `QueryEvent::PromptBlocked` (`Running::prompt_blocked`), and the
turn's end skips `verify_goal_after_turn` for it. `continue_goal_after_set` is unchanged: a blocked prompt is never the
`/goal X` control turn (goal turns skip UserPromptSubmit). The queue still drains after the turn.

Not changed, and not part of this item: Rust verifies after any other completed main turn of an active desktop goal,
including an ordinary prompt typed while the goal is active, while the Node desktop path above starts no goal step
after an ordinary prompt either. That is a wider difference in `specs/fork-rust-goal-verifier.md` rule 1 and needs its
own decision (it was possibly chosen from observed desktop behavior). The audit's claim that "Node returns before goal
handling (turn.ts)" is imprecise: the early return in `turn.ts` skips the model loop; the goal steps are absent because
the desktop path never schedules them, as above. The "Known divergence" under rule 6 in `fork-rust-agent-parity.md` is
closed by this item; that file is not edited here.

Edge: the marker is set from the `PromptBlocked` event, which is sent when the blocked input has a human message
(always, for a typed prompt). A blocked slash command that expands to no human message keeps the old behavior.

Test: `session/src/hook_rows_tests.rs` `a_blocked_prompt_gets_no_post_turn_goal_step` (an active unmet goal, then a
blocked prompt: `PromptBlocked`, `TurnFinished(Success)`, and no second verification request).

## 2. Hook input fields

Node's command hook stdin is the whole `HookInput` plus aliases (`createCompatibleHookStdin`,
`core/src/hooks/configured-runner-input.ts`). Producers: `core/src/runtime/methods/hooks.ts` and
`core/src/tool/executor/hook-flow.ts`. Rust builds the same object in `crates/hooks/src/input.rs`
`node_compatible`, only on the app-server's Node-compatible path. The new values travel in
`HookContext::node` (`NodeHookFields`), so the Claude Code input, HTTP hooks and prompt hooks do not change.
JSON `undefined` is left out of Node's stdin, so "absent" below means the key is not written. None of these is ever
`null` in Node.

| Field                | Event                          | Node value                                                                                                                                                                                                                                                  | Rust                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| -------------------- | ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `toolCallCount`      | Stop                           | `state.toolCallCount`: tool calls of the user turn, summed per batch (`executableToolCalls.length`)                                                                                                                                                         | Built. `LoopState::tool_calls` adds each committed batch's `tool_use` blocks, kept across Stop continuations, reset when an unmet `/goal` starts a new Node turn. Set for `Stop` only (Node has no SubagentStop). `0` when no tool ran.                                                                                                                                                                                                                                   |
| `reason`             | PermissionRequest              | `permissionDecision.reason ?? "Tool <name> requires approval"`                                                                                                                                                                                              | Built. The text of the ask decision (the message the prompt shows), `Tool <name> requires approval` when it is empty. Wording follows Rust's decision text, which can differ from Node's for the same tool.                                                                                                                                                                                                                                                               |
| `attachmentsSummary` | UserPromptSubmit               | one line per attachment: `<n>:<type>:<path>`, else `<n>:<type>:inline:<len> chars`, else `<n>:<type>`, joined by `\n`; absent without attachments                                                                                                           | Built from the input's `File` blocks. `type` from the media type (`image`, `video`, `pdf`, else `file`). A local path ref is the path; a `zcode-artifact://` ref or a stored copy is the inline form with the UTF-16 length of the URI. Absent for text-only input and for a steered input.                                                                                                                                                                               |
| `artifactRefs`       | PostToolUse                    | `[artifactPath]` from `findArtifactPath(output)`: the first of `persistedOutputPath`, `rawOutputPath`, `artifactPath`, `outputPath` on the output object (Bash sets them for a kept output file and a background task), or the budget artifact; else absent | Built for the part Rust has: a result whose `display` carries one of those keys (Bash past the inline cap under `node_desktop`, key `outputPath`). Absent otherwise. A result the budget persists gets its artifact after the PostToolUse hook (the hook may replace the output), so Node's artifact value for an oversized non-Bash result is missing. A backgrounded Bash result has no path in its display.                                                            |
| `model`              | SessionStart, source `compact` | `<provider>/<model>` of the session selection                                                                                                                                                                                                               | Built through `NodeHookFields::session_model` (a selection on the event would also change the default model of its prompt hooks, so it is not used). The Claude Code payload keeps the model id.                                                                                                                                                                                                                                                                          |
| `reason`             | SessionEnd                     | always `"close"`                                                                                                                                                                                                                                            | Built. The Node stdin writes `"close"`; the Claude Code input keeps Rust's end reason (`clear`, `logout`, ...).                                                                                                                                                                                                                                                                                                                                                           |
| `requestId`          | PermissionRequest              | the id of the permission request registered before the hooks run (`permission-request.ts`)                                                                                                                                                                  | No data source. Rust mints the interaction id in the session actor when the request is registered, which is after the PermissionRequest hooks (D10: hooks decide first). The key is absent. Node's field is required, so a hook that reads it gets `undefined` here. Inventing an id would not match the `PermissionRequested` event the desktop shows, so none is sent. Minting the id before the hooks needs a preset id on `InteractionRequest::Permission`; not done. |

### Tests

- `crates/hooks/src/input_tests.rs`: `node_input_carries_the_stop_count_the_permission_reason_and_the_attachments`
  (also `artifactRefs` and the absent keys), `the_node_only_inputs_are_not_sent_on_other_events_or_in_the_claude_code_input`,
  `node_session_start_names_the_provider_and_model`. They compare the stdin JSON keys and values with what Node's
  builders produce for the same event, derived from the Node source named above. Node itself was not run here.
- `crates/tools/src/pipeline_hook_tests.rs`: `under_node_hooks_the_permission_request_carries_the_reason`,
  `under_node_hooks_the_post_tool_use_names_the_output_file`.
- `crates/query/src/stop_hooks_tests.rs`: `the_stop_event_counts_the_tool_calls_of_the_turn`.
- `crates/session/src/hooks_tests.rs`: `the_attachments_summary_follows_node`,
  `the_prompt_event_carries_the_attachments_summary`.
- `crates/compact/src/hooks_tests.rs`: `session_start_runs_inside_every_compaction_before_post_compact` (the model name).
- `crates/session/src/hook_rows_tests.rs`: `a_blocked_prompt_gets_no_post_turn_goal_step` (item 1).

### Known differences left

- `requestId` is absent; `artifactRefs` misses the budget artifact and background Bash.
- `attachmentsSummary` for a web-remote attachment uses the App's artifact URI length, not the length of the URI Node
  would store the content under. Raw `Image` / `Video` blocks (TUI paste) are not summarized; the Node stdin is only
  built for the desktop app-server, which sends `File` blocks. Node's `url` attachment type has no Rust source.
- `reason` of PermissionRequest is Rust's decision text.
