# zcode-rs: a background command's notice waits for the request after its launch result

## Problem

A model launches a background Bash command. If the command ends before the next model request is built, Rust folded the
completion notice into the same request that carries the launch result (`Command running in background with ID: ...`).
The notice was absorbed at the tool boundary and `normalize` merged it into the last `tool_result`. Node sends the launch
result bare, and the notification goes in its own later request. The desktop E2E case `background` / "Bash completion
notification" shows the difference: the fixture for the launch-result request matched the merged request, the turn ended,
and no separate notification request followed.

## What Node does

Node's tracker starts watching a background command only after the launch tool result is delivered to the model.
A command that ended earlier is reported to the model in a later request (about 60 ms later in the capture), never in
the request that carries its own launch result. If the reply to the launch result ends the turn, the notification wakes
the model with a new request.

## Rules

1. Owner: the session actor (`session/src/steering.rs`, `claim_steering`). It already owns the next-notice lane and the
   tool-boundary claim, so no second write path is added.
2. When the actor commits a tool result (`turn.rs`, `record`) whose text launched or moved a background command, it
   remembers the task id in `Running::launched`. The id is read from the result wording by
   `kernel_api::env_shell::launched_task` (the launch, manual background and timeout-moved texts of `tools`
   `bash_output`; a unit test in `tools` pins the wording to the reader).
3. A claim for notices (the tool boundary, not the text-only steer claim) takes `launched` and leaves out the shell
   notices of those commands. They stay in the lane, unacknowledged. The claim empties `launched`, so the next claim takes
   them.
4. If the model's reply to that request ends the turn, the held notice is still in the lane, and the end of the turn opens
   a notification turn for it as before. Nothing is lost: the notice is acknowledged only after it is committed, as
   before. Nothing is delivered twice: the notice is taken once, by the claim or by the turn that opens for it.
5. Notices of other commands (launched earlier, or by other tools) are not held and join the same boundary.
6. Out of scope: subagent child sessions (`agents` crate forwarder) keep their delivery path; the stored history shape
   of notices (`node-store`) is not touched.

## Acceptance

- `session` test `a_notice_waits_for_the_request_after_its_launch_result`: a launched command and another command both
  end before the launch result is committed. The request carrying the result has the other command's notice and not the
  launched one's. A third request, opened by the held notice after the reply ended the turn, carries it exactly once, and
  both notices are acknowledged.
- Desktop E2E `background` "Bash completion notification" passes in Rust mode (box run).
