# Subagent background Bash seal (Rust follows Node)

## Rule

A subagent that reaches its terminal is sealed. A background Bash command it started and that is still running does not
keep it alive, and the command's completion notice is dropped. It is not delivered to the child, does not wake it, and
is not sent to the top-level session.

## Node evidence

- `apps/zcode-cli/packages/core/src/runtime/methods/subagent.ts`, the `finally` after `childRuntime.executeTurn`:
  `childRuntime.sealBackgroundTaskNotifications({reason: cancelled ? "subagent_cancelled" : "subagent_terminal"})`, then
  `retire()` (a normal end) or `close()` (a cancel).
- `runtime/methods/background-notifications.ts` `sealBackgroundTaskNotifications` sets `backgroundTaskNotificationsSealed`
  on a `subagent_child` runtime only.
- `runtime-task/notification-policy.ts` `shouldSuppressSealedSubagentBashNotification`: a sealed child runtime suppresses
  a notice whose tool is `Bash` or whose registry task is `local_bash`. It is checked when a notice is queued
  (`runtime/helpers/runtime-tools.ts`, returns false so nothing is enqueued) and when it is persisted
  (`background-notifications.ts`, `settleDroppedBackgroundNotification(..., "subagent_notifications_sealed")`). The
  notice is dropped. It is not routed to the parent.
- The process itself: `retire()` (`runtime/agent-runtime.ts`) lets existing background tasks finish and releases the
  runtime when none is left, so a command is left to run to its end (a subagent background Bash is cancelled after
  `subagentBackgroundBashMaxMs`, one hour, `tool/executor/background-tasks.ts`). `close()` is used only when the
  subagent was cancelled and cancels running background tasks.
- E2E: `conversation-session/background`, "background subagent 内部 background Bash 完成后只做 child cleanup": the
  parent gets exactly one task notification (the agent's own) and the child is not requested again.

## Rust behavior

- A background subagent that ends while commands of its child session still run is not parked for them. It ends and
  sends its own notice once, with the plain note (not the "still running" note).
- Notices of the child's own commands that reached its mailbox but were not merged at a tool boundary are dropped at the
  end (`routing::settle`). Notices of other sources (a child subagent's) are resumed with or sent on as before.
- After the agent is `Finished`, the forwarder (`shell_notices::forward`) takes a command notice from the executor
  ledger, drops it and acknowledges it. The command is left to finish; Rust does not kill it at the end (Node `retire`).
- While the agent runs, a notice still goes to its mailbox and is merged at a tool boundary, as before. The seal starts at
  the terminal, as in Node.
- Parking stays for a live background child agent or a running monitor (the `deferred` keepalive). `routing::release`
  ends such an agent when the last of them ends, whatever commands its child session still runs.
- A cancelled subagent (Node `close()` cancels its commands) keeps Rust's existing stop path; this change does not alter it.

## Kept as is

- A notice of a child session with no live agent entry (after a restart, or after `/clear` removed a finished nested
  child's entry) still goes to the top-level session (specs/fork-rust-agent-parity.md, "After a restart"). Node has no
  runtime for such a child either; the case is not changed here.
- `-p` still lists the child's running commands as background work (`shell_notices::background_commands`), so a
  one-shot run waits for the command to end before it exits. Node's `-p` behavior for a sealed child's task is not checked.
- The `keepalive` argument of the notification text builder is now always false for these paths; it is left in place.

## Tests

- `agents` `shell_notices_tests.rs`: a subagent with a running command ends and the command's notice wakes nothing, in
  interactive and `-p` mode (one agent notice, no second run, the notice acknowledged and not at the top level); a
  late notice after the end is dropped; a foreground subagent likewise.
- `agents` `monitors_tests.rs`: a monitor that ends while another command runs lets the agent end.
- E2E (Linux box, Rust): `conversation-session/background/conversation-session-background`, the case above.
