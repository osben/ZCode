# Rust: ended subagent previews in the snapshot manifest

## Rule

The snapshot `subagents` manifest carries `ended`: one preview per child whose latest row is not running
(`success`, `failed` or `cancelled`). The Activity capsule draws its ended agents from this list, and a stopped
agent reads "stopped" only when its entry is `cancelled`.

Each preview has `childSessionId`, `subagentType`, `title`, `summary`, `status`, and, when the row has them,
`agentId`, `startedAt`, `endedAt`. `title` is the title the child showed while it ran (else its type). `summary` is the
row's summary text.

The list is a display preview, not the history directory (`endedTotal` and the cursor queries stay that):
newest `endedAt` first, ties by child id descending, at most 100 items, `title` capped at 256 characters,
`subagentType` at 128, `summary` at 4096.

## Reference

Node `apps/zcode-cli/packages/bootstrap/src/zcode-protocol-v4/product-projection.ts`: the subagent manifest build
(`ended` from the latest row of each child) and `boundEndedSubagentPreviews`. Schema:
`packages/shared/src/zcode-protocol-v4/snapshot.ts` (`subagentProjectionStateSchema`). UI consumer:
`SessionPane.tsx` (`endedSubagents={subagents.ended}`) and `ConversationStatusPanel.tsx` (`endedAgents`).

## Cold seed and retention

A cold open has no subagent rows, so the manifest would stay empty and the capsule would hide. Node seeds it from the
session store (`v4-bridge.ts` builds `subagentsSeed` from `listSessionSubagents`; `product-projection.ts`
`seedSubagents` merges it) and keeps what the previous manifest held when a child has no row
(`materializeSubagentProjection`: `retainedEnded`, the union of `previous.childSessionIds`, and "a newer previous end
beats the row's").

Rust does the same:

- The Live pump's full-history read (`completed_activity::read_seed`, the same `ended_outcomes` classification
  `session/subagents` uses) also returns the persisted children that are not running and their ended previews.
  `Projection::seed_subagents` merges them into the manifest and the delta goes out as `state.updated.subagents`.
  A child with no confirmed end (`lost`) is a directory entry only, not an ended preview. A running child is left to
  the kernel table and its row.
- An entry the manifest already holds is replaced only by a later `endedAt`.
- `materialize_subagents` keeps a previous ended preview and a previous child id that no row owns, and a previous
  ended preview with a later `endedAt` than its row's stays.
- A rewind rebuilds the projection (the manifest starts empty) and reads the history again with the cut children
  left out, so a revoked child does not come back.

Not ported: Node's marking of rows whose child the store does not know as invalid (`invalidSubagentChildSessionIds`).

## Before and after

Before: the manifest had `running` and `endedTotal` only, so `subagents.ended` was undefined on the Rust runtime and
the capsule never showed an ended agent. Desktop E2E `execution/send-message-resume-stop` (SAT12) stopped a resumed
subagent and waited for `[data-activity-result="stopped"]`: the running count, the composer count and the running
row all settled, only the stopped result never appeared (`stoppedShown: false`).

After: the stopped child is listed with status `cancelled` and the capsule shows it.

## Acceptance

- `projection/subagent_rows_tests.rs` `ended_children_are_previewed_in_the_manifest`,
  `a_cold_seed_puts_the_persisted_ended_children_in_the_manifest`,
  `a_cold_seed_leaves_running_children_out`, `a_seeded_end_that_is_newer_than_the_row_wins_and_a_row_owns_its_child`,
  `a_retained_ended_preview_survives_row_changes`, `a_rebuilt_projection_does_not_bring_back_a_cut_child`.
- `fork/subagents_tests.rs` `settled_children_leave_out_a_running_child`, `settled_children_leave_out_a_launch_a_rewind_cut`;
  `fork/completed_activity_tests.rs` `a_lost_child_is_a_directory_entry_and_not_an_ended_preview`.
- Desktop E2E `execution/send-message-resume-stop` and `conversation-session/subagents/activity-subagent-retention`
  on the Rust runtime (the latter restarts the app and expects the ended child in the capsule).
