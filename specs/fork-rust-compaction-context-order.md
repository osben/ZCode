# zcode-rs: where the re-announced context goes after a compaction

## Problem

After a compaction that keeps a tail, the rule files, the git status and the date are gone from the window. Node puts
them back before the summary. Rust added them at the next step, after the kept tail.

Wire of the desktop E2E case `subagent-respond-to-coordinator` (MCS, text anchor), the request after a reactive compaction:

- Node: `user[rules, git status, summary]`, `system[date]`, `assistant[kept text]`, `user[wrapped steer]`
- Rust: `user[summary]`, `assistant[kept text]`, `user[rules, git status, attribution, steer]`, `system[...]`

The mid-turn steer after a text-only assistant reply needs a user or tool anchor to fold into a system turn. Node has none
there and wraps the steer in a user reminder. Rust had the announcements as a user message right after the kept text, so
that message was an anchor and the steer was folded. The E2E asserts the wrapped form and failed (`index -1` in
`assertIncomingMessage`).

## What Node does

- `buildCompactLeadingAnnouncements` (`runtime/methods/context-refresh.ts:456`), called from `compact-active.ts:603`
  only when the kept tail is non-empty:
  - instructions: a full announcement, only if the kept tail has no instruction announcement. A change to an announced
    file is not sent here, the next request adds the delta after the tail.
  - session context (git status): read again for the current directory, left out when the kept tail has one.
  - date: left out when the kept tail has any date announcement, compared by source and not by content.
- `buildPostCompactRuntimeEntries` (`runtime/helpers/compact.ts:75`) orders the window: context prefix, these
  announcements, the summary, the kept tail, the compaction attachments.
- Persistence (`compact-persistence.ts:300-374`): the announcement records are written before the summary record, and
  their ids go to the summary's `compaction` part as `metadata.compactLeadingMessageIds`. Cold read
  (`agent/compact-session.ts:14-79`) puts the declared records before the summary and skips them when it slices a
  preserved segment.
- With an empty kept tail nothing is placed before the summary. The next request announces at the end.

## Rust change

- `PostCompactContext::leading(request, kept, boundary)` (kernel-api) returns the group. The context crate builds it with
  the same code as the per-step announcements (`announce_group`), with the three rules above. The id of the boundary
  being committed keys the rule-file cache, so the step that follows hits it and sends nothing again.
- The attribution reminder is not part of the group on the desktop. See "Attribution reminder" below.
- The compaction engine asks for it when the tail is non-empty, for a subagent too (see "Subagent compaction"). A failure
  drops the group and the next step announces it.
- `CompactResult.leading` holds it. `CompactResult::into_messages` is the one commit order for the main loop and for
  `/compact`: boundary, leading, summary, restored. This covers the TUI and `-p`.
- node-store: the leading rows are saved before the summary, `metadata.compactLeadingMessageIds` is written beside
  `metadata.rustCli`, and `summarizedMessageCount` does not count them.
- node-records: the active window starts with the declared rows (Node `compactActiveSessionMessages`), a preserved range
  skips every declared row, and hydration puts the boundary before the first declared row so that the cold history has the
  same order as the live one. This also reads Node-written sessions with the declaration, which the cold read used to drop.

## Forked session

Node remaps the declaration when it copies a session (`runtime/helpers/steering.ts:257`, in the `compaction` branch of
the part clone): each id in `metadata.compactLeadingMessageIds` goes through the message id map, and an id with no child
copy is dropped, not kept and not an error ("older forks copied metadata verbatim and may leave parent session IDs").
The leading rows are saved before the summary, so they are already in the map when the compaction part is cloned.

node-store `fork_clone` does the same in its `compaction` branch (`part`). The rest of the part metadata, `rustCli`
included, stays where it was. The fork boundary anchors (`fork_boundary.rs`, `productTurnId`) are not touched.

## Subagent compaction

`compact-active.ts:603` has no subagent gate: Node runs `buildCompactLeadingAnnouncements` for a child with a non-empty
kept tail too, and the child's own context decides what the group holds. For a desktop child that is the date (compared
against the tail by source) and the rule files when its profile has `injectAgentsMd`; never the git status, because
`resolveSessionContextAnnouncement` only reads it for the main thread (`context-refresh.ts:152`, `:672`).

Rust drops the gate in the compaction engine. The engine carries the child's `inject_agents_md` into the context request, so
a child with the flag off gets no rule files before the summary, as in a step. The git status keeps following
`ContextConfig::subagent_git_status`. The other attachments of a compaction (listings, plan, restored files) stay
main-thread only.

## Attribution reminder

Node has no attribution reminder: core has no such source and no attribution setting, and it never re-announces one after a
compaction. zcode-rs had one (source `remote_session_change`) on every surface. Under the desktop communication prompt
(`CommunicationPrompt::Node`, the app-server) it is now left out on every thread, the main thread too (a child was already
excluded), so neither the group before the summary nor a step carries it. The TUI and `-p` keep it. The commit and pull
request lines still reach the model through the Bash tool text.

## Run log events

The E2E case `subagent-compact-delivery` orders compactions and deliveries from the agent's JSONL log (Node
`runtime/methods/compact.ts:67,138,252,291,466,507`, `subagent-messages.ts:66`, `runtime-command-queue.ts:48`). The case
reads them from `ZCODE_LOG_DIR` for Node. zcode-rs writes the same line shape to `<storage>/rust-cli/log` and had no such
events, so all 43 scenarios failed with "runtime compact started event missing" (also before the group change above).

- `compact.started` / `compact.completed` (manual), `compact.auto.*`, `compact.reactive.*`, at info level, with the
  session id and status. The engine writes them: `started` when the compaction has enough history to run, `completed`
  when the summary is built.
- `background_task.notification.runtime_enqueued` when a finished child's notice goes to the session's channel, and
  `subagent.response.runtime_enqueued` when a RespondToCoordinator message does. Both carry `commandId` (unique per
  enqueue) and, when the child came from an Agent tool call, `parentToolCallId`. Level info: the release build writes no
  debug lines.
- The case reads `<storage>/rust-cli/log` when `ZCODE_E2E_AGENT_RUNTIME` is `rust`, the way
  `conversation-session-background-bash-output` already branches on it.

## Acceptance

- Context: a tail with no announcements gets instructions, session context and date in that order, and the next step adds
  none of them. Sources already in the tail are skipped, a stale date included.
- Compact engine: the group is asked for with a non-empty tail and the committed boundary id, for a subagent too and with
  its `inject_agents_md`; not for an empty tail. `into_messages` orders boundary, leading, summary, restored.
- Context: a child's group follows the child rules (no rule files with the flag off, no git status on the desktop). Under the
  Node communication prompt no thread announces the attribution reminder; the lean surfaces keep it.
- node-store `fork_clone`: the declared ids are remapped, an unmapped id is dropped, other part metadata is kept.
- Run log: the compact and enqueue events above, each with the fields the case reads.
- node-store: the leading rows are declared, `summarizedMessageCount` leaves them out, and a cold read returns boundary,
  leading, summary, kept tail.
- Desktop E2E `conversation-session/subagents/conversation-session-subagent-respond-to-coordinator` passes on Rust.
