# zcode-rs: when a background command's notice joins the next request

## Problem

Two desktop E2E cases (`conversation-session/background`) pull in opposite directions.

- "Bash completion notification": the model launches a fast background Bash (`printf`) and nothing else in the round.
  Node sends the launch result bare. The completion notice goes in its own later request. Rust used to fold the notice
  into the request that carries the launch result, so the turn ended and no separate notification request followed.
- "background notification ... active tool-loop": the model launches a background Bash and, in the same round, calls a
  wait Bash. Node folds the completion notice into the request after that round, next to the wait result. A first rule
  (hold the notice of every command launched since the last claim) held this one too, and the case failed.

## What Node does

Node does not look at the launch result when it decides. It drains whatever is in its runtime command queue at one
point, and a notice is in the queue only if the command was seen finished before that point.

- The drain: `runtime/methods/turn-loop.ts:79-93` runs `drainPendingRuntimeCommandsForActiveLoop` before a request that
  carries new input (`normalInputPreparationPending`, after a complete tool batch). It takes every queued
  `task-notification` (`runtime/methods/runtime-command-active-loop.ts:22-90`, `getByMaxPriority("next")`) and stores it as
  `task_notification_steer` in the same request.
- The enqueue: `tool/executor/background-tasks.ts` `trackBackgroundTask` (:89) is called by the tool call itself, after its
  result event (`tool/executor/call-runner.ts:822`). It polls once at once (:382) and waits for the terminal state
  (:386); both end in `maybeEnqueueBackgroundTaskNotification` (:310, :499), which calls
  `enqueueBackgroundTaskNotification` (`runtime/methods/background-notifications.ts:25`).
- The window: a command's notice joins the next request if the command is seen finished between the end of the tool call
  that launched it and the drain, which comes right after the last tool call of the round. A Bash launch resolves when the
  process has started (`packages/adapters/src/exec/node-execution-adapter-lifecycle.ts:262-269`, `commitBackground` on
  the `started` event). The terminal snapshot exists only after the run has settled (:313, `finalizeBackgroundTaskRecord`;
  `waitForBackgroundTask` :364), which takes an exit plus output settlement, longer than the few milliseconds between
  the launch result and the drain.

So the rule is about the window, not the launch result:

- A command launched by the last tool of the round has an empty window. Its notice is queued after the drain and rides
  a later request (or opens a notification turn).
- A command launched earlier in the round, with another tool running after it, has that tool's run time as its window. A
  command that ends inside it (the wait Bash in the second case lasts 200 ms, the command 50 ms) is queued before the
  drain and joins the request after the round.

Node's outcome for the last-tool case is a race that it always wins in practice, because process exit handling is slower
than the gap. Rust sees a command end sooner than Node does, so Rust needs a deterministic stand-in for the gap
(next section). The stand-in does not read clocks.

## Rules

1. Owner: the session actor. `turn.rs` `record` folds each committed tool result into `Running::launched`
   (`note_launches`); `steering.rs` `claim_steering` reads and empties it. No second write path.
2. A tool result that reports a launch (`kernel_api::env_shell::launched_task`: the launch, manual background and
   timeout-moved texts of `tools` `bash_output`; a unit test in `tools` pins the wording to the reader) adds its task
   id to `launched`.
3. Any other tool result (success or error) clears `launched`: a tool ran after the launch, so the command had a window.
   Results are committed in call order (Bash runs serially), so the fold follows the model's call order.
4. A claim for notices (the tool boundary, not the text-only steer claim) takes `launched` and leaves out the shell
   notices of those commands. They stay in the lane, unacknowledged. The claim empties `launched`, so the next claim takes
   them.
5. If the model's reply ends the turn, a held notice is still in the lane, and the end of the turn opens a notification
   turn for it as before. Nothing is lost and nothing is delivered twice: the notice is acknowledged only after it is
   committed.
6. Notices of other commands (launched in an earlier round, or followed by a tool) are not held and join the boundary.
7. Out of scope: subagent child sessions (`agents` crate forwarder) keep their delivery path; the stored history shape
   of notices (`node-store`) is not touched.

## Acceptance

- `session` test `a_notice_waits_for_the_request_after_its_launch_result`: a launched command and another command both
  end before the launch result is committed, and the launching tool is the last of the round. The request after the round
  has the other command's notice and not the launched one's. A third request, opened by the held notice after the reply
  ended the turn, carries it exactly once, and both notices are acknowledged.
- `session` test `a_notice_of_a_command_launched_before_another_tool_joins_the_round`: the same two commands end, the
  launching tool is followed by another tool in the round. The request after the round carries both notices once.
- `tools` test pins the launch wordings (including ids with periods) to `launched_task`.
- Desktop E2E `background` passes in Rust mode (box run): "Bash completion notification" and "background notification
  ... active tool-loop" both green.
