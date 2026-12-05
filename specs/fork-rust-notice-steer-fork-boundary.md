# Rust: mid-turn notice row, completion boundary and product turn id

Rust must store the same history shape as Node for a turn that absorbed a background notice, so that a fork of that
turn (and the desktop E2E that reads the rows) sees the notice inside the turn.

## Rules

1. Mid-turn notice. A notification the main loop absorbs at a tool boundary is stored as Node's background notice
   message: `source` and `metadata.source` are `background_task`, `metadata.inputPresentation` is
   `task_notification_steer`, `metadata.originMeta` is built like the idle notice's, `semantics.kind` is
   `background_notification`, `visibility` is `model-only`. One message per notice. The idle notice (it opens a turn)
   keeps `task_notification`.
   The in-memory message stays the `queued_command` attachment (`commandMode: task-notification`). The part keeps the
   `rustCli` attachment marker, so a cold read returns the identical attachment: the model text after a restart is the
   text of the live request, and the projection, the TUI fold and rewind are unchanged. Rows written before this change
   (source `queued_command`) read as before. Node's own cold read of a steer notice (no marker) is unchanged.
2. Completion boundary. When a turn ends in success (`Fact::TurnEnded` with `Completed`), the store writes on the
   turn's final assistant, merged into its existing anchor:
   `turnId` (the batch's turn, when known), `historyRoundCount` (assistant entries of the turn), `orderedMessageIds`
   (the raw message ids from the segment start through the final assistant, mid-turn notices included),
   `boundaryMessageId` (the final assistant) and `goalBoundary` (`{kind: "none"}`, or a snapshot of the session goal
   with its active-run fields cleared and the verification entry ids up to the boundary). It runs in the same batch as
   `lastOutcome` and the usage row, before `TurnFinished`, so a fork offered by that event finds it.
   The segment start is the message that opened the turn (a real user input, or the first of the notices that opened a
   turn on their own). A typed steer absorbed into the turn moves the start to the latest steer, as Node's drain does
   (`currentUserMessageId = latestMessageId`); a notice does not move it.
   Nothing is written when the turn is interrupted or failed, when the last input has no reply, or when the opener
   cannot be told (a turn a scheduled task opened: the scan reaches an earlier turn's boundary first). Node also
   writes no anchor when it has no exact segment.
   A write failure rolls back only itself and is logged, like the usage row.
3. Product turn id. The first fork of a turn adds `productTurnId` to the parent's boundary anchor (Node
   `persistResolvedAnchor`). Its value is the message that opened the product turn, which is never a mid-turn notice and
   differs from the segment start when a steer moved it. A boundary that already has one is not written again, so
   a later fork leaves the parent rows byte for byte as they are. The child's copy of the anchor names the child's copy
   of that message (Node `createForkIdentityMap`: the product turn id maps to the child message id).
   The write happens inside the fork's transaction, before the copy, only for a fork of a conversation message (not a
   selection side chat).

## Node references

- Notice message: `core/src/runtime/methods/background-notifications.ts`, `persistBackgroundTaskNotificationBatch`
  (`midTurn ? "task_notification_steer" : "task_notification"`); call sites in `runtime-command-active-loop.ts`.
- Boundary: `core/src/runtime/methods/stable-fork-boundary.ts`, `persistStableForkCompletionBoundary`, called from
  `turn.ts` after goal accounting and before TurnComplete is published.
- Segment start: `turn-guide-drain.ts` (`state.currentUserMessageId = drained.latestMessageId`) and `steering.ts`
  (`latestMessageId: messageIds.at(-1)`, guides only).
- Product turn id: `bootstrap/src/zcode-protocol-v4/stable-fork-target.ts`, `persistResolvedAnchor`;
  `core/src/runtime/session-fork-commit/builders.ts`, `createForkIdentityMap` (`addProductTurn`);
  `core/src/runtime/helpers/steering.ts`, `cloneMessageAnchorForFork` (`productTurnIdMap`);
  `product-projection.ts` (a turn with a persisted message uses that message id as its product turn id).

## Not changed

- Node's refusal of a fork whose row has no usable anchor (`guard.forkTargetAmbiguous`). Rust forks such a row as before.
- The copied goal: the Rust fork keeps copying the goal state the legacy way, and does not remap the target and verifier
  ids inside a copied `goalBoundary` snapshot.
- The stored text of a mid-turn notice is the wrapped model text, like the idle notice's (Node stores the bare envelope).
  Both read back the same in Node and Rust.
- A turn that Node's `historyRoundCount` counts compaction rounds for: Rust counts assistant entries only.
- The `queued_command` steer prompts (typed steers) keep their attachment rows.

## Before and after

Before: the mid-turn notice was a `queued_command` attachment row, no assistant row had `orderedMessageIds` or
`boundaryMessageId`, and no anchor had `productTurnId`. Desktop E2E `conversation-session/background`, case
"background notification 会在 active tool-loop 下一轮模型请求前合流", failed at
`fork-background-history.ts:104` (no message with `inputPresentation: "task_notification_steer"`).

After: the case passes on the Rust runtime.

## Acceptance

- `node-store/src/fork_boundary_tests.rs`: notice row shape and unchanged read-back; idle presentation; boundary of a
  completed turn; no boundary for an interrupted or failed turn; notice-opened turn; typed steer start; goal snapshot;
  first fork adds `productTurnId`, child maps it, later forks leave the parent alone.
- `records_tools_tests.rs` registers the boundary anchor as the one difference from the Node fixture of the tool turn.
- Desktop E2E on the Rust runtime: `conversation-session/background` (the notice case) and the fork specs.
