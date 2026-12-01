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

Not ported here: Node's retention of an ended entry whose row left the window, and its cold-seed merge from the
persisted child directory. The Rust manifest is rebuilt from the rows it holds.

## Before and after

Before: the manifest had `running` and `endedTotal` only, so `subagents.ended` was undefined on the Rust runtime and
the capsule never showed an ended agent. Desktop E2E `execution/send-message-resume-stop` (SAT12) stopped a resumed
subagent and waited for `[data-activity-result="stopped"]`: the running count, the composer count and the running
row all settled, only the stopped result never appeared (`stoppedShown: false`).

After: the stopped child is listed with status `cancelled` and the capsule shows it.

## Acceptance

- `projection/subagent_rows_tests.rs` `ended_children_are_previewed_in_the_manifest`.
- Desktop E2E `execution/send-message-resume-stop` on the Rust runtime.

`subagents/activity-subagent-retention` also fails on the Rust runtime, earlier, because `[data-status-capsule="activity"]`
never shows. That is a separate cause and this change does not cover it.
