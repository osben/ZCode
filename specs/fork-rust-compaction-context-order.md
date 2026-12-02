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
- Rust also puts the attribution reminder in the group, because Rust announces it with the same group at every step
  (Node has no such reminder). It is compared against the kept tail like before. Without this the attribution would be the
  first message after the kept text and anchor the steer again.
- The compaction engine asks for it when the tail is non-empty and the compaction is not a subagent's (as the other
  attachments of the compaction are main-thread only). A failure drops the group and the next step announces it.
- `CompactResult.leading` holds it. `CompactResult::into_messages` is the one commit order for the main loop and for
  `/compact`: boundary, leading, summary, restored. This covers the TUI and `-p`.
- node-store: the leading rows are saved before the summary, `metadata.compactLeadingMessageIds` is written beside
  `metadata.rustCli`, and `summarizedMessageCount` does not count them.
- node-records: the active window starts with the declared rows (Node `compactActiveSessionMessages`), a preserved range
  skips every declared row, and hydration puts the boundary before the first declared row so that the cold history has the
  same order as the live one. This also reads Node-written sessions with the declaration, which the cold read used to drop.

## Not in this change

- A forked session: node-store `fork_clone` does not remap `compactLeadingMessageIds` (Node `steering.ts:257` does). The
  ids of a fork then point at rows of the parent, the declaration finds nothing and the fork loses the announcements on a
  cold read, which is what Node documents for older forks. Left to the fork persistence work.
- A subagent's compaction still announces after the kept tail.

## Acceptance

- Context: a tail with no announcements gets instructions, session context and date in that order, and the next step adds
  none of them. Sources already in the tail are skipped, a stale date included.
- Compact engine: the group is asked for with a non-empty tail and the committed boundary id; not for an empty tail or a
  subagent. `into_messages` orders boundary, leading, summary, restored.
- node-store: the leading rows are declared, `summarizedMessageCount` leaves them out, and a cold read returns boundary,
  leading, summary, kept tail.
- Desktop E2E `conversation-session/subagents/conversation-session-subagent-respond-to-coordinator` passes on Rust.
