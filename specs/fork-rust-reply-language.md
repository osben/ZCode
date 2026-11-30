# zcode-rs: the agent reply language as Node handles it

Status: user decision 2026-11-29. Applies to the desktop app-server only (`spec.node_desktop`). The TUI and `-p` keep their
prompts: they have no Host, read nothing and announce nothing (see "The TUI and `-p`").

Node's own code is the source of truth, not `docs/i18n/agent-reply-language.md` (that file is right about behavior and
wrong in one place, see rule L2):

- `apps/zcode-cli/packages/core/src/runtime/helpers/runtime-reminders.ts`: `LANGUAGE_REMINDER_HEAD`,
  `buildLanguageReminderBody`, `languageOfReminderBody`, `LANGUAGE_CLEARED_REMINDER`, `escapeLanguage`.
- `core/src/runtime/methods/context-refresh.ts`: `appendRuntimeContextAnnouncements`, `readCurrentReplyLanguage`,
  `buildRuntimeContextAnnouncements`, `restateContextAfterCompact`, `latestAnnouncedLanguage`.
- `core/src/runtime/methods/turn-loop.ts`: `collectInputAttachments` (where the announcements run).
- `core/src/runtime/methods/title-generation-sidecar.ts`: `buildTitleMessages` (the title rule).
- `bootstrap/src/zcode-protocol/workspace-model-runtime.ts`: `createReplyLanguageReader` (the reverse request).
- `packages/shared/src/zcode-protocol/index.ts`: `zcodeSessionReadReplyLanguageResultSchema`,
  `ZCODE_REPLY_LANGUAGE_REQUEST_TIMEOUT_MS`; `packages/shared/src/validationAppSettings.ts`: `replyLanguageSchema`.
- Host side, unchanged: `packages/services/src/zcode-agent/zcodeAgentService.ts` answers `session/readReplyLanguage` from
  memory (the value is owned by Main, see the Node doc).

## 1. What changes

Before, zcode-rs had no reply language: it never sent `session/readReplyLanguage`, never wrote a `language` reminder, and
its session title ignored the setting. A user who set "日本語" in Settings got replies that followed the conversation
language, on the Rust agent only.

After, on the desktop app-server, the model gets Node's `# Language` reminder when the Host's setting changes, Node's
clear reminder when it is removed, the restated reminder after a compaction, and the session title is asked for in that
language. The bytes are Node's, replayed from goldens written by Node's own code.

## 2. Rules

L1. **Owner.** The Host owns the value (Main holds it in memory and pushes it to every window's Host). zcode-rs owns no
copy: it asks, uses the answer for one collection, and keeps nothing. What the model was told lives only in the history
(the `language` attachments), as in Node, so a cold resume needs no extra state.

L2. **When it is read.** On every collection of the main thread's input attachments (the same step that collects the
environment and model announcements: the run's start and the end of each tool round), through the reverse request
`session/readReplyLanguage` with params `{ sessionId }` (the session of the request; a fork reads under its own id).
Never cached, never pushed. The read does not depend on the environment section: Node's reader runs before the
environment is resolved, and the announcement sits in the `main_turn` block, not in the `env_info` block of
`buildRuntimeContextAnnouncements`. So an incognito profile without `environment`, a context without an `env_info` section
and a custom `--system-prompt` still announce the language. (The Node doc says the gate is the same as the environment's;
the code is not, golden flows "no env_info" and "no context result".)

L3. **Which requests.** Only the main thread. Node's `querySourceForTask` returns `main_turn` for every task type except
`subagent_child`, `workflow_child` and `nested_workflow_child`; a fork and a side chat are main. In zcode-rs the main
thread is `QuerySource::MainThread`; subagent children and workflow actors run as `QuerySource::Subagent`, so they neither
read nor announce. A compaction restates through `post_compact` (main thread only, decided by the compact engine).

L4. **Reading.** The reverse request has the one reader channel of the other Host preferences: `Context::peer.request`
after `host_ready()` (a Host that promised the attach acknowledgement drops earlier reverse requests), bounded by
`ZCODE_REPLY_LANGUAGE_REQUEST_TIMEOUT_MS = 2000` for the wait for the acknowledgement and the answer together. Not
`session/requestRuntimePreferences` (that answer is cached per session, this one must not be) and no second channel
design.

L5. **Result and failure.** The answer is `{ language: string | null }`, strict (no other key). A string is trimmed with
JavaScript `trim()` (zod `.trim()`), must then be non-empty and at most 256 code points (zod counts code points, not
UTF-16 units: 256 astral characters pass, 257 do not). Anything else (a blank string, too long, a non-string, an extra key,
a missing key) is an invalid answer. Every failure is a skip: a timeout, a disconnect, a JSON-RPC error of any code
(`-32601` too: Node's reader throws it, core skips), an invalid answer. A skip announces nothing and changes nothing; it is
never read as "unset". The next collection asks again. The failure is logged at debug (`reply_language.read_skipped`), as
in Node, because it happens as often as the message flow.

L6. **Announcing.** `previous` is the body of the last `language` attachment in the active history (`history::active`: the
last compaction boundary and the segment it preserved, unwrapped, compared by text, so a record written by Node dedupes
too). The preserved segment stays before the boundary in the log, so a scan from the boundary alone would announce again a
language the kept tail already holds (E2E RL05 counts exactly one reminder). Then:

- the Host gave a language `L`: announce the body for `L` when it differs from `previous`;
- the Host gave `null` (unset): announce the clear text when `previous` exists and differs from the clear text; with no
  `previous` announce nothing;
- the read was skipped: announce nothing.

So `set, unset, unset` gives one language reminder and one clear reminder, `unset` alone gives nothing, and
`set A, unset, set A` gives three reminders (the same value after a clear is announced again).

L7. **Text.** Node's `buildLanguageReminderBody`, byte for byte (the golden `bodies`):

```text
# Language
Always respond in <Language>. Use <Language> for all explanations, comments, and communications with the user. Technical terms and code identifiers should remain in their original form.
Maintain full orthographic correctness for <Language>, including all required diacritical marks, accents, and special characters. Never substitute accented characters with their ASCII equivalents (e.g., never write "nao" for "não", "fur" for "für", or "loeschen" for "löschen").
```

`<Language>` is the trimmed value, escaped: `&` `<` `>` become `&amp;` `&lt;` `&gt;` (in that order, so an existing `&lt;`
becomes `&amp;lt;`), every control character (`\p{Cc}`: U+0000 to U+001F and U+007F to U+009F) and U+2028 and U+2029
become `&#N;` with the decimal code. Quotes and everything else stay. The clear text is
`The language preference was cleared. Match the user's language.`.

L8. **Where it sits.** One persisted `language` attachment, source name `language`, no `data` (Node stores the source name
only), role system like `model` (it is not in the user-role list; with a model that takes system messages in the middle it
rides the system fold, otherwise the user side, as the other attachments do). In the request the order is environment,
machines, model, language, then the other listings (Node: environment, model, output style, language, then the ToolSearch
announcement, the agent listing and the skills). Rust has no output style attachment, so the language follows the model.

L9. **Compaction.** Node's `restateContextAfterCompact`: after the environment and model, when the kept segment has no
`language` attachment, the latest `language` attachment of the pre-compact history is restated with the same text; a
latest that is the clear text is not restated. The restate does not read the Host and is not behind the environment gate
(an incognito profile without `environment` still restates).

L10. **Title.** The session title and the goal summary title (both Node `generateTitleCandidate`) replace the rule
`- Use the user's primary language.` of the title system prompt with
`- Write the title in <Language>. Keep technical terms and code identifiers in their original form.` when the history holds
a language announcement. `<Language>` is recovered from the body of the latest `language` attachment of the active history
the way Node does (`languageOfReminderBody`: the length gives the language, the body is rebuilt and must equal
the original byte for byte), so it is the escaped value. A clear text as the latest, a body that does not round trip, or
no attachment keeps the rule. The title does not ask the Host. The language is taken when the title request is queued (Node
takes it when the request is built, a few microseconds later, with no await between).

L11. **Sessions of the other surfaces.** The TUI and `-p` install no reader (no Host), so none of the rules above fires:
no read, no reminder, no restate after a compaction (also for a desktop session resumed there: the old `language`
attachment stays in its history, a compaction persists no new one), no title rule.

The timeout is the constant `ZCODE_REPLY_LANGUAGE_REQUEST_TIMEOUT_MS = 2_000` of `packages/shared`; Node's reader passes
it as is and reads no environment variable for it, so Rust's 2 s matches and has no override either. `/language` of the TUI is unchanged.

L12. **`/context`.** `language` counts as a reminder (Node's classifier counts every known system reminder source:
`isKnownSystemReminderSource`). Node's preview does not read the Host, so it undercounts a pending announcement; zcode-rs
counts the real request, which holds it.

## 3. Owner and event order

```text
Settings page ──► Main (value in memory) ──► each window's Host (memory)          [Node, unchanged]

zcode-rs, one collection of the main thread's input attachments
 query loop ── turn_attachments ──► PromptAssembler::turn_group
      │                               │ main thread? (QuerySource::MainThread)
      │                               ▼
      │                         ReplyLanguageSource::read(session)               [kernel-api trait]
      │                               │ implemented by HostReplyLanguage         [protocol-zcode]
      │                               ▼
      │                      Context::host_ready()  ── wait for the attach ack ─┐
      │                      Context::peer.request("session/readReplyLanguage", { sessionId })
      │                               │                                          │ 2 s in all
      │                               ▼                                          │
      │                    Host: answers { language } from memory ◄──────────────┘
      │                               │
      │                      parse: trim, 1..=256 code points, strict keys
      │                               │ Ok(Some / None)        Err(any failure)
      │                               ▼                        ▼
      │                 language::announce(log, reading)       skip (debug log)
      │                               │
      │                               ▼
      │              AttachmentMessage { source: "language", text: <system-reminder>body</...> }
      │                               ▼
      └── persisted with the other attachments, sent in the request after `model`

compaction: engine ──► PostCompactContext::post_compact_with_history ──► language::restate(pre, kept)  (no Host read)
title:      session actor start_title ──► reply_language::latest(log, active history) ──► TitleModel::generate
```

The text functions (`body`, `of_body`, `latest`, the clear text) live in `kernel-api/src/reply_language.rs`, because
three crates need them (context writes the reminder, session reads it for the title, protocol-zcode validates the
answer). The assembler owns the announce and restate decisions (`context/src/language.rs`). `protocol-zcode` owns the
transport (`reply_language.rs`). The composition root (`cli/src/frontends/app_server.rs`) builds the reader and hands it to
the kernel through `Extensions::reply_language` only on the desktop app-server (`spec.node_desktop`, the same pattern as
`options::instruction_lookup`).

## 4. Acceptance cases

Golden: `crates/context/tests/golden/reply-language.json`, written by `scripts/rust-cli/reply-language-goldens.ts` from
Node's real functions. To write it again, from the repository root: `pnpm --filter "@zcode/core^..." build` once (Node's core
imports the built packages; the output is git-ignored), then
`TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.nested-goldens.json pnpm exec tsx scripts/rust-cli/reply-language-goldens.ts`. Rust replays it (`crates/context/src/language_golden_tests.rs`,
`crates/kernel-api/src/reply_language_tests.rs`, `crates/protocol-zcode/src/reply_language_tests.rs`).

1. `bodies`: for every input (quotes, newlines, control characters, U+2028 and U+2029, astral, `$&`, an existing `&lt;`) the
   body equals Node's, and `of_body` gives Node's language back; the tampered bodies give nothing.
2. `flows`: for each scenario the announced reminders of every step and the language history the model sees after it (the
   active history, with the kept tail before the boundary as in the real log) equal Node's:
   unset from the start; set and the same again; changed; cleared, cleared again, set again; failed reads between;
   compaction with and without a kept language, after a clear, with nothing announced, twice in a row; no `env_info`; no
   context result; a fork; a subagent child, a workflow child and a nested workflow child.
3. `replies`: a Host answer is valid or not as Node's zod schema says, and the language is the trimmed value (padding with
   NBSP and BOM, 256 and 257 characters, 256 and 257 astral, combining marks, extra key, missing key, wrong types).
4. `titles`: the latest language of a history as Node's `latestAnnouncedLanguage`; the title request replaces the rule only then.
5. The assembler reads once per collection on the main thread, never for a `Subagent` source, never for `Compact` or `Side`
   requests, never without a reader (TUI and `-p`); a failed read announces nothing and the next collection asks again.
6. A record written by Node (wrapped text, no `data`) dedupes the same body; a different body announces again.
7. The reader sends `{ sessionId }` to `session/readReplyLanguage` only after `host_ready`, times out after 2 s, treats a
   JSON-RPC error of any code as a failure and never as unset, and sends nothing on a second ask from cache (there is none).
8. `options` / assembly: the reader is installed only when `spec.node_desktop`.
9. `/context` counts `language` as a reminder.
10. A title request with a language announcement in the history carries the replaced rule, with the clear text or without an
    announcement the original rule, for both the session title and the goal summary.

Where they run:

- cases 1 and 4: `crates/kernel-api/src/reply_language_tests.rs`;
- case 2 and the assembler side of 5 and 6: `crates/context/src/language_golden_tests.rs`, `language_tests.rs`;
- case 3 and 7: `crates/protocol-zcode/src/reply_language_tests.rs`;
- case 8: `crates/cli/src/assemble/options_tests.rs`;
- case 9: `crates/query/src/composition_tests.rs`;
- case 10: `crates/session/src/title_model_tests.rs` (the text) and `title_tests.rs` (the actor reads the history). The goal summary
  uses the same `start_title` and `generate` path as the session title, so one test covers both;
- the whole path through a real `zcode-rs app-server --stdio` process and a recorded model endpoint:
  `crates/cli/tests/reply_language.rs` (a language reaches the model and the title, no setting sends nothing, a `-32601`
  error and a blank answer skip the reminder and the turn runs).

The other integration fakes of the desktop Host (`project_memory_*`, `acp_agent_turns`) answer `{ language: null }`, as Node's
test doubles must (the Node doc says a double that answers only some reverse requests waits the full timeout otherwise).

## 5. Known differences

- **Concurrency of the read.** Node starts the read before it resolves the environment so the two waits overlap. zcode-rs
  reads in order. Same bytes, up to 2 s later in the worst case (a Host that does not answer).
- **Cancellation.** Node passes the turn's abort signal to the reader and throws if the turn was aborted while it waited.
  zcode-rs has no abort token in the context builder: the read is bounded by its 2 s and the run's own cancellation
  drops the request afterwards.
- **No output style attachment.** Rust does not announce the output style as an attachment (it is in the system prompt), so
  the order is model then language; with no output style set Node's order is the same.
- **`/context` preview.** Node's preview never reads the Host; zcode-rs counts the real request (see L12).
- **Compaction SessionStart context.** Node adds the compact SessionStart hook context after the restated reminders;
  zcode-rs has its own place for hook context. Not specific to the language.
- **Title timing.** The title takes the language when the title request is queued, Node when it builds the messages; no
  announcement can land between them.

## 6. The TUI and `-p`

They keep what they have. There is no Host to read, so no reader is installed and the reminder never appears. Giving them a
reply language would be a setting of their own (the TUI's `/language` is the UI language, not this) and a decision of the
user; the request that led to this spec was limited to the desktop app-server.

## 7. Desktop E2E that cover it

- `packages/desktop/test/e2e/conversation-session/context/conversation-session-reply-language.test.ts` (RL01 to RL09, both
  projections, the title rule in RL01 and RL07, compaction in RL05, cold resume in RL06, clear in RL08).
- `packages/desktop/test/e2e/settings/agent/settings-agent-behavior-reply-language.test.ts` (SAB04, the setting itself).
- `packages/desktop/test/e2e/settings/agent/settings-agent-behavior.test.ts` (SAB01 and SAB03 list the row).
