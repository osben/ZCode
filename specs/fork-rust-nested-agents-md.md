# zcode-rs: nested AGENTS.md as Node delivers it

Status: user decision 2026-11-29 (close the "Known differences that remain" of the instruction file lookup in
[fork-rust-agent-parity.md](fork-rust-agent-parity.md), section "Project instruction file lookup on the desktop
app-server"). Applies to the desktop app-server only (`spec.node_desktop`, `InstructionLookup::Node`). The TUI and `-p`
keep the `nested_memory` attachment (`docs/specs/rust-cli/context.md` section 11.6), unchanged.

Node's own code is the source of truth. [nested-agents-md.md](nested-agents-md.md) is the guide to it. The Node
sources are `core/src/context/nested-instructions/{discover,history,touched-paths,tracker}.ts`,
`core/src/tool/executor/nested-instructions.ts`, `core/src/tool/executor/result-serialization.ts`
(`appendFormattedContextToSerialization`, `resolveFormattedContextBudgetBytes`),
`core/src/runtime/helpers/nested-instructions-context.ts`, and `adapters/src/fs/{index,text-metadata}.ts` (the reader).

## 1. What changes

| Topic     | Rust before (desktop)                                                              | Rust after (desktop)                                                                                                                                          |
| --------- | ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Delivery  | One `nested_memory` attachment per file, committed after the tool round, next step | One `<system-reminder>` block appended to the model content of the tool result that touched the folder                                                        |
| Triggers  | Read, Write, Edit                                                                  | Read, Edit, Write, Glob, Grep (`path` or live cwd), Bash (live cwd after the call). ApplyPatch: see the checks file                                           |
| Budget    | None                                                                               | 16 KiB per file, 64 KiB per visible context, deepest kept, whole reminder inside the tool's result budget                                                     |
| Dedupe    | Touched files (any Read, Write, Edit) and earlier `nested_memory` attachments      | Provider-visible history: a reminder marker, or a visible full Read of the file with its numbered body                                                        |
| Reader    | UTF-8 lossy, NUL check                                                             | Node's detection: BOMs, binary test, UTF-8, GB2312, GBK, GB18030, UTF-16LE. An unreadable file is skipped                                                     |
| Text      | `str::trim` for the announced body; an empty file is not delivered                 | CRLF to LF and trailing `\n` removed only. An empty file is delivered with an empty body. The startup body is trimmed with JavaScript `trim()` on the desktop |
| Subagents | Gated by `inject_agents_md`                                                        | Own history, own delivered set. Gated by incognito only, as Node                                                                                              |

## 2. Rules

Numbers continue [nested-agents-md.md](nested-agents-md.md). Where a rule is the same as there, it only says so.

N1. **Profile.** `InstructionLookup::Node` selects this path. `ContextConfig::instruction_lookup` stays the one owner
of the choice. Under `AllAncestors` nothing here runs and `nested_memory` works as before. Under `Node`,
`nested_memory` is not produced (no second delivery).

N2. **Trigger.** A call triggers discovery when its handler returned a result: `ToolExecution::returned`, set by the
pipeline where the tool's `call` returned `Ok`. An error-shaped output of a returned call (Bash with a non-zero exit)
triggers, as in Node (`call-runner.ts` calls `appendNestedInstructions` after both PostToolUse branches). A call that
failed, was refused, was denied or was aborted does not. A result with a non-text block (image, document, tool
reference) gets no reminder (known difference 2). The call's tool name and `input` give the locations:

| Tool                  | Input                                              | Location                                                             |
| --------------------- | -------------------------------------------------- | -------------------------------------------------------------------- |
| `Read`/`Edit`/`Write` | `file_path`, a string that is not blank after trim | file: its directory is checked. The value is not trimmed and not NFC |
| `Glob`/`Grep`         | `path`, a string that is not blank after trim      | unknown: stat decides. A folder is checked, a file checks its folder |
| `Glob`/`Grep`         | no `path`                                          | the live cwd, as a folder                                            |
| `Bash`                | none                                               | the live cwd after the call, as a folder                             |

A relative value resolves against the live cwd with Node's `resolveNestedInstructionPath`: normalize or resolve, no
`~`, no trim, no NFC. On win32 `/c/x` becomes `C:\x` first. Other tools trigger nothing. The live cwd is the session's
shell cwd when the call's result is handled (`env_shell::current_dir`).

N3. **Scope and ignored paths.** Same as Node R2 and R3. The containment root is the session workspace root only
(`request.workspace.root`); `--add-dir` directories are not roots here, Node has one root. A location outside the root,
or equal to it, gives no candidate. An explicit Glob/Grep `path` outside the root is rejected before any stat. The
candidate name is `AGENTS.md` (Node `DEFAULT_PRIORITY_FILES`, no production caller overrides it). A candidate whose
key is the file the call touched or a startup source (the user file and the Project file of the session's current
instruction snapshot, by path, not by content) decides its folder as empty: there is no fall back.

N4. **Reader.** One read per candidate, as Node's `readTextFile({ path, maxBytes: 16384 })`:

1. `stat`: a file gives its size; a directory, a special file or a missing path gives no candidate. A missing path
   is cached as a miss for 30 s per session (Node `NESTED_INSTRUCTION_MISS_TTL_MS`). Other stat errors are logged at
   debug and not cached.
2. Read at most 16384 bytes. When the file is larger, an incomplete UTF-8 sequence at the cut is dropped when what
   remains is valid UTF-8 (`trimTruncatedUtf8Tail`). `bytesRead` is the length after that trim.
3. Detect the encoding on those bytes (`detectTextEncoding`): a UTF-8 BOM, then a UTF-16LE BOM, then a binary test (a
   NUL byte, or more than 30 percent control bytes), then strict UTF-8, then GB2312, GBK and GB18030 by a decode and
   encode round trip that may drop up to 3 trailing bytes. Nothing fits: the file is skipped (logged at debug).
4. Decode (the BOM stays a U+FEFF character; UTF-16LE ignores an odd trailing byte), then replace every `\r\n` with
   `\n`. A lone `\r` stays.
5. `truncated` is `size > 16384` or `size > bytesRead`.

N5. **Reminder text.** The lines are, in this order: one marker line per selected file, the intro, then for each
selected file `Instructions from: <path relative to the root, with / separators>`, the content with trailing `\n`
removed (nothing else is trimmed, so U+0085 and U+FEFF stay), and when truncated
`[truncated: showing first <bytesRead> of <size> bytes]`. The marker is
`[nested-agents-md path=<JSON string of the absolute path> bytes=<bytesRead>]`. The lines are joined with `\n`, every
`<system-reminder` and `</system-reminder` (case-insensitive, with a word boundary after `reminder`) gets its `<`
replaced by `&lt;`, and the result is wrapped as `<system-reminder>\n...\n</system-reminder>`. An empty file is
delivered: its body line is empty. The intro is Node's `REMINDER_INTRO`, byte for byte. Under the Node profile the body of a startup instruction file,
when it is announced, is trimmed with JavaScript `trim()` (U+0085 stays, U+FEFF goes), where `str::trim` did the
opposite. The TUI and `-p` keep `str::trim` (`Layout::js_trim` is off there).

N6. **Budget.** Constants: 16 KiB per file, 64 KiB per visible context, 30 s miss TTL. The order is Node's:

1. No room (`maxReminderBytes <= 0`): no stat, no read.
2. Directories: every directory from each location up to, not including, the root, deduplicated by key, then sorted
   deepest first (a stable sort). The first existing file per folder is found by stat (in Node in parallel; the order of
   the result is the same).
3. Nothing found: return. History is not scanned.
4. For each found file, deepest first: skip when the history has its key; skip without a read when
   `min(size, 16384) > 65536 - history bytes - reserved bytes`; read; skip when the whole reminder with this file added
   to the selected ones no longer fits `maxReminderBytes`; reserve (a duplicate key or `bytes + reserved > 65536 -
history bytes` skips); select.
5. Emit the selected files root first (sorted by depth, ascending).

`maxReminderBytes` is `max(0, budget - returned - 2)`, where `budget` is `min(maxModelBytes, maxInlineBytes)` of the tool
(Node `resolveMaxModelBytes`) and `returned` is the UTF-8 length of the result's text (the non-empty text blocks joined
by a blank line, after the pipeline's own result budget, which is Node's `serialization.content`). The budgets are Node's
tool metadata: Read 262144, Edit 100000, Write 100000, Glob 100000, Grep 20000, Bash 30000, any other tool 100000
(`DEFAULT_RESULT_BUDGET`). The reminder is appended whole or not at all; its marker is never written without its body.

N7. **Dedupe from provider-visible history.** The history is the run's messages since the last compaction boundary,
which is what the next request sends. A key is delivered when:

- a tool result that is not an error has a `<system-reminder>\n` block whose leading lines are markers (the probe stops
  at the first line that is not a marker, so file text cannot fake one). `bytes` of every such marker add up to the
  visible nested bytes; or
- a full Read of that file (a `Read` call with no `offset` and no `limit`, or null ones) has a result that is not an
  error, is not Rust's `FILE_UNCHANGED` text and has a numbered first line (`(?:^|\n)1\t`). A relative `file_path` resolves
  against the live cwd at the time of the probe (Node's known limit).

Compaction and resume drop the entries, so the file can be delivered again. Nothing is stored apart from this
history, the in-flight reservation (N8) and the miss cache.

N8. **Reservation.** One model response is one `ToolBatch`. It keeps the keys and bytes delivered by its own calls
that are not in the history yet (a streamed call finishes before the assistant message is committed). The history and
the reservation never count a file twice: a reserved key that the history already has adds no bytes. The reservation
ends with the batch, which is the settlement point.

N9. **Where it runs.** In `ToolBatch::complete`, after the pipeline returned (hooks and result budget done), before the
result message is built. The `ToolFinished` event keeps the raw output (the UI row is the tool's own, as in Node where
the row comes from the handler output). Only the committed `tool_result` carries the reminder. The request wire form is
`result text + "\n\n" + reminder`, the same string Node sends.

N10. **Gates.** A tool that cannot trigger (anything but Read, Edit, Write, Glob, Grep and Bash, so every MCP, Agent
and WebFetch call) returns before any file system, environment or shell call, as Node resolves the touched paths first
and stops when there are none. Incognito without `projectInstructions`: nothing (same as Node R9). `inject_agents_md: false` does
not disable it (Node's gate is incognito only). A subagent has its own history and delivered set (R8): its
`ToolBatch` reads its own run history. Failure is never fatal (R11): any error is logged at debug and the result is
unchanged. An aborted call gets no reminder.

N11. **Cold projection.** A resumed session shows a tool row from the stored display, or, when none is stored, from the
result text. That text now has the reminder block at its end, so the cold projection cuts a trailing nested reminder
from the text it shows. Live rows are untouched (N9).

N12. **Logging.** `debug` only, event names `instructions.nested.discovered` and `instructions.nested.skipped`, with
relative directories and counts, no content.

## 3. State owners

| State                                | Owner                                                                          | Lifetime                         |
| ------------------------------------ | ------------------------------------------------------------------------------ | -------------------------------- |
| Delivered set and visible bytes      | The run's history since the compaction boundary (no copy)                      | As long as the entries           |
| Reservation (keys and bytes)         | `ToolBatch` (query)                                                            | One model response               |
| Miss cache                           | `PromptAssembler` (context), per session                                       | 30 s per entry, dropped on close |
| Startup sources, root, platform, cwd | Context ports: the session's instruction snapshot, workspace, env facts, shell | Session                          |
| Profile                              | `ContextConfig::instruction_lookup`                                            | Process                          |

## 4. Event order

```text
model response streams, tool_use blocks end
  |
  v  ToolBatch::add -> execute (Pipeline: hooks, permission, call, PostToolUse, result budget)
  |        Pipeline::call returned Ok  ->  ToolExecution { returned: true, .. }
  v
ToolBatch::complete(index, execution, history)          history = run history so far (assistant not yet
  |                                                     committed while the model still streams)
  |-- ToolFinished(raw output) ----------------------> UI row (no reminder)
  |-- returned && not aborted && text-only result?
  |      ContextBuilder::tool_result_reminder(call, history, &mut reservation)
  |          profile Node? incognito? facts? ........... else None
  |          targets(tool, input, live cwd) ............ none -> None
  |          budget(tool) - returned - 2 ............... <= 0 -> None
  |          directories deepest first, stat (miss cache)
  |          history probe (markers, full Read) ........ only if a file exists
  |          read (16 KiB, detect, decode), measure, reserve
  |          -> wrapped reminder (or None)
  |-- result text += "\n\n" + reminder
  v  Ready { tool_result message } ... commit_batch commits it -> history now holds the marker
next request: normalize sends the tool_result with the reminder inside it
compaction / resume: entries before the boundary are gone, markers with them -> deliverable again
```

## 5. Interfaces

- kernel-api `nested_instructions`: `NestedCall { session, workspace, tool, input, text }`, `NestedReservation`
  (keys and bytes, owned by the batch), `result_budget_bytes(tool)`, and the text helpers `result_text`, `append` and
  `strip`/`strip_content`. `ContextBuilder::tool_result_reminder(&self, call, history, reservation) -> Option<String>`,
  default `None`. `SubagentContext` and `ForkContext` forward it.
- kernel-api `ToolExecution::returned` (serde default false), set by the tool pipeline where the tool's `call` returned `Ok`.
- base `text_encoding`: `detect` and `decode`, moved from protocol-zcode `attachment_text`, which now uses them.
- context: `nested_node` (the discovery, `Env::reminder`), `nested_node_paths` (Node's path rules), `nested_node_history`
  (the probe and the marker), `nested_node_read` (the reader). `PromptAssembler::tool_result_reminder` builds the `Env`.
  The `nested_memory` attachment is skipped, and `Scope::nested` returns nothing, under the Node profile.
- query: `ToolBatch` owns the reservation; `ToolBatch::complete` and `next_completion` take the run's history, which
  `respond` passes from the stream and from `commit_batch`.
- protocol-zcode: the cold projection calls `strip_content` on the stored result.

Acceptance cases, the known differences and the verification are in
[fork-rust-nested-agents-md-checks.md](fork-rust-nested-agents-md-checks.md).
