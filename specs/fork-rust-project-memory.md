# Rust app-server: Node project memory (extraction, dream, index)

Status: plan, written 2026-11-28 against origin/fork 2a6be7026. Slices 1 to 6 are implemented (sections 6.1 to 6.6). This is the row "Memory: recall,
extraction and dream" of [fork-node-agent-removal.md](fork-node-agent-removal.md). Parent spec:
[fork-rust-agent-parity.md](fork-rust-agent-parity.md), section "No zcode-rs auto-memory on the desktop app-server".

Scope: the desktop app-server (`node_desktop`). The TUI and `-p` keep the zcode-rs auto-memory exactly as it is. Paths
below are relative to `apps/zcode-cli/packages/` for Node, to `packages/rust-cli/crates/` for Rust, and to the repository root
when they start with `packages/`, `apps/` or `specs/`.

Prompt texts are not copied here. They contain long dashes and are frozen in files that are the goldens:
`packages/shared/src/system-prompt.ts` (constants) and `core/tests/fixtures/memory/*` (rendered output).

## 0. What Node's code already decides

These are not open questions.

| Item                                                                      | Decision                                                                                                                                                                                                                                                               |
| ------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Semantic recall (selector request, `relevant_memory` reminder)            | Dormant: `core/src/memory/project-memory-retrieval-branch.ts:4` is the constant `false`, with no setting, flag or protocol field behind it. Not ported. Its fixtures (`selector-request.json`, `recalled-memory.md`, `main-memory-semantic-recall.md`) are not copied. |
| Automatic Dream (`runProjectMemoryDream`, the 24 h and 5 session gate)    | No caller (`core/src/runtime/helpers/project-memory-dream.ts:91` says so). Not ported. The timing evaluator (`core/src/memory/dream.ts:21`) is dropped with it.                                                                                                        |
| Manual `/dream`                                                           | Live: turn dispatch `core/src/runtime/methods/turn.ts:185,506`, slash entry `packages/shared/src/zcode-slash-command-help.ts:45`. Ported. `apps/zcode-cli/docs/design/v2/memory/README.md` is stale here (it says there is no `/dream`).                               |
| Index truncation text                                                     | The code wins: `core/src/memory/index-content.ts` elides the middle. README section "索引截断提示" and Rust `memory/src/entrypoint.rs` describe an older algorithm.                                                                                                    |
| `-p` and `--memory-bench`                                                 | Node CLI only (`cli/src/prompt-command.ts:277`). Not ported; they go with the Node CLI.                                                                                                                                                                                |
| `adapters/src/memory-diagnostics/**`                                      | Unrelated: V8 heap and crash evidence of the Node process (its `CONTRACT.md`). Not memory of the agent. Not ported.                                                                                                                                                    |
| Agent execution telemetry (`project_memory_extract`, `_dream`, `_recall`) | `contracts/src/telemetry/agent-execution.ts:11`. Rust emits no agent execution telemetry for any operation (title, compact, goal). Same here.                                                                                                                          |
| Storage                                                                   | No DB tables, no migrations, no `setting.json` keys. Files only, under the CLI storage root. The Dream journal directory is already `fork_`-prefixed (`.fork_dream-journal`). `memoryEnabled` is an existing Host setting.                                             |

## 1. Node facts

### 1.1 Switches

Env vars: none. Node project memory reads no `ZCODE_*` variable (`ZCODE_DISABLE_AUTO_MEMORY` is a Rust auto-memory name).

| Switch                                                             | Default         | Read at                                                                                                                                                                                                                                          | Effect                                                                                                                                                                                                                                                                |
| ------------------------------------------------------------------ | --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Host `memoryEnabled` (Settings, Memory, "Workspace Memory")        | false           | `packages/shared/src/validationAppSettings.ts:596`; Host answer of `session/requestRuntimePreferences` (`packages/shared/src/zcode-protocol/index.ts:2255`); `bootstrap/src/zcode-protocol/server-operations.ts:3736,3857-3865,4062`             | Read once at root runtime creation or cold resume and frozen. Off writes `memory: {enabled: false}` into the runtime config. Fork, selection side chat and subagent copy the parent's value (`:3835-3838`). A Host that answers -32601 or -32020 gives off (`:3811`). |
| Host `memoryIndexAsContext`                                        | false           | same answer (`index.ts:2256`), `server-operations.ts:4059`                                                                                                                                                                                       | `memory.indexAsContext`: the index renders as its own background block, not under the instructions banner (`core/src/context/sections/request-user-context.ts:27,80`).                                                                                                |
| `features.memory`                                                  | true            | `contracts/src/config/index.ts:330`, `adapters/src/config/index.ts:290`, `bootstrap/src/app/runtime-config.ts:202-204`                                                                                                                           | Off disables everything below.                                                                                                                                                                                                                                        |
| `memory.use`                                                       | true            | `adapters/src/config/index.ts:295`, `runtime-config.ts:209`                                                                                                                                                                                      | Off: no root, no prompt, no extraction, no dream.                                                                                                                                                                                                                     |
| Incognito profile key `memory`                                     | profile         | `runtime-config.ts:202` (forces `enabled` false); `core/src/runtime/helpers/project-memory-dream.ts:80` (the session is not a Dream source)                                                                                                      | An incognito session without `memory` neither reads, writes nor feeds Dream.                                                                                                                                                                                          |
| `memory.extractionEnabled`                                         | true            | `core/src/runtime/helpers/project-memory-extraction.ts:41`                                                                                                                                                                                       | Only the Node `-p` path sets false. Not a desktop input.                                                                                                                                                                                                              |
| `modelExecution.memoryExtraction: "skip"`                          | absent          | `core/src/runtime/methods/turn.ts:1098`; set for off-peak child turns (`core/src/runtime/methods/subagent.ts:597`)                                                                                                                               | No extraction after that turn.                                                                                                                                                                                                                                        |
| Task type                                                          | `interactive`   | `core/src/runtime/helpers/project-memory.ts:10,21-28`                                                                                                                                                                                            | Main-equivalent only: `interactive`, `fork`, `selection_side_chat`, `workflow_parent`. Workflow and subagent children get no project memory.                                                                                                                          |
| Storage root                                                       | `<storage>/cli` | `runtime-config.ts:201`                                                                                                                                                                                                                          | `memory.cliStorageRoot`; none means no memory.                                                                                                                                                                                                                        |
| System prompt overrides `memory-guidance`, `-extraction`, `-dream` | none            | `bootstrap/src/system-prompt.ts:30` reads `$HOME/.zcode/system-prompt/<key>.md` (trimmed, empty ignored); not applied to subagent and workflow children (`core/src/runtime/methods/context.ts:152`); off under incognito `systemPromptOverrides` | Replace the guidance body, the extraction body, the dream body. The dream tail is never replaceable.                                                                                                                                                                  |

The gate function is `resolveEnabledProjectMemoryRoot` (`core/src/runtime/helpers/project-memory.ts:4-19`): `enabled` and
`use !== false` and a storage root and a main task type. Foreground prompt, permission, extraction and dream all call it.

### 1.2 Storage layout and file formats

```text
<cli-storage-root>/memories/projects/<slug>-<hash16>/memory/
  MEMORY.md                  index, one line per memory, no front matter
  <name>.md                  one fact per file, lower-case .md, top level
  .consolidate-lock          Dream lock (JSON marker, or "0" after a failed run)
  .consolidated-at           empty file; its mtime is the last successful Dream (the Host viewer reads it)
  .fork_dream-journal/       one JSON file per Dream run
```

- Key (`core/src/memory/project-root.ts:10-24`): source is `workspaceIdentity?.trim()` or the resolved absolute workspace path
  (lower-cased on Windows). `hash16` is the first 16 hex of sha256 of the source. The slug is the lower-cased basename
  (`[^a-z0-9._-]+` to `-`, trimmed, 48 chars, empty gives `project`), and is always `project` when an identity is used.
  Example: sha256 of `/Users/dev/My Project` starts with `d1a4e7359d303977`, so the directory is `my-project-d1a4e7359d303977`.
- Inputs of the root (`project-memory.ts:12-18`): the persisted workspace path (`config.workspacePath ?? workspaceRoot`), not the
  command cwd. An execution worktree session and a `cd` do not change the root. Siblings share it.
- Fact file: front matter `name`, `description`, `metadata.type` (`user`, `feedback`, `project`, `reference`), body. Written by
  the model through Write/Edit. The runtime stamps `metadata.node_type: memory` and `metadata.originSessionId` once, only when
  the origin is missing or empty (`core/src/memory/origin-session.ts:8-51`, called from `core/src/tool/handlers/write.ts:131` and
  `edit.ts:535`): the front matter is parsed with the `yaml` package `Document`, `node_type` is put first in `metadata`, the
  document is serialized again with `Document.toString()`. That rewrites the whole block, not only `metadata`: a scalar longer
  than 80 UTF-16 units is folded, children are indented by two spaces, a flow map is rewritten, a quoted empty origin keeps its
  quote style. The line ending of the opening fence decides the line ending of the rewritten block (a file with LF in the fence and
  CRLF below it comes out LF in the block). A file whose front matter is missing, broken (a YAML error such as `: ` in a plain
  value or a duplicate key), or whose `metadata` is not a map is written untouched. So is a map with no `metadata` key: `set`
  stores a plain object there, which is not a map node (checked against yaml 2.9.1; section 6.3). A front matter with no
  content at all (only blank lines) is stamped, because the document has no root yet and `set` builds a real mapping. The same
  stamp applies to a custom agent's own root.
- Index (`core/src/memory/index-content.ts:16-130`): drop a leading YAML block, drop top-level HTML comment tokens found by
  `marked` `Lexer` (`gfm: false`), trim, then cap at 200 lines and 25,000 UTF-16 units. Over the cap the middle is replaced by a marker
  line, 30 percent of the budget stays at the head, 70 percent at the tail, and a fixed warning line is appended. Exact rules (checked
  against Node in slice 2): the YAML block is `^---\s*\n[\s\S]*?---\s*\n?` with no line anchors, so the closing `---` need not start a
  line and may sit inside a value, and an opener that is not followed by a newline is no block at all. The lexer replaces every `\r\n`
  and `\r` by `\n` for the whole text, so CRLF survives only when the text has no `<!--` (the stripper returns early). The head and tail are
  counted in lines too: with the marker line and its two blank lines 197 lines are kept (59 at the head, 138 at the tail); over the
  character cap the budget is 25,000 minus the marker length minus 4 (the two `\n\n` joins), split 30 to 70 by `Math.floor(budget * 0.3)`.
  A repeated link reference definition is dropped by the lexer, so it disappears from the text whenever a comment makes the lexer run.
- Sensitive path segments and the journal directory are never writable by the memory tools
  (`core/src/memory/memory-file-path.ts:7-33`).

### 1.3 Where memory shows up in a Main request

All of it only when the gate is open.

| Where                                            | What                                                                                                                                                                                                                                                                        | Source                                                                                                                                                            |
| ------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| System, section `# Memory`                       | Node default body with `{{memoryRoot}}/`. Sent even when the directory is empty. Order: after session guidance, before Context management. Override key `memory-guidance`.                                                                                                  | `core/src/context/builder.ts:191-201`, `core/src/context/sections/memory.ts`, `packages/shared/src/system-prompt.ts:131`. Golden: `main-memory-default-index.md`. |
| System, section `# Memory, notes and feedback`   | Fixed text, sent for every main session whether memory is on or not. Order: after Context management and Finishing work.                                                                                                                                                    | `core/src/context/builder.ts:208`, `core/src/context/dynamic-sections.ts:13`                                                                                      |
| First user context (announcement `instructions`) | `Contents of <root>/MEMORY.md (user's auto-memory, persists across conversations):` plus the formatted index, after any AGENTS.md sources. A non-empty index alone makes the preamble appear. With `indexAsContext` it is a separate block with its own heading and footer. | `request-user-context.ts:31-121`. Golden: `main-memory-index.md`.                                                                                                 |
| Read state                                       | The index is seeded into `readFileState` (full content, revision, `isPartialView` when the formatted text differs from disk), so Write/Edit of an unchanged full index needs no Read.                                                                                       | `core/src/runtime/methods/context.ts:259-296`                                                                                                                     |
| Context init and compaction                      | Root created best effort (mkdir failure only logs), index read once at init and again at each compaction; a read error other than not-found keeps the already announced text.                                                                                               | `context.ts:232-250,345-440`                                                                                                                                      |
| `memory_update` reminder                         | Added once to the next request after a Dream touched files.                                                                                                                                                                                                                 | `core/src/runtime/methods/turn-loop.ts:427-445`. Golden: `memory-update.md`.                                                                                      |

### 1.4 Foreground write boundary

`applyMemoryFilePermission` (`core/src/tool/executor/memory-file-permission.ts:19-46`, called at `permission-flow.ts:193` and at the
`updatedInput` recheck `permission-input-recheck.ts:58-74`): a Write or Edit whose resolved path is inside the memory root, ends in
`.md`, and has no sensitive segment is allowed (`ruleId memory.file.markdown`), also in plan mode. It never overrides an
explicit deny (except `mode.plan.nonReadOnly`), `alwaysAsk`, a project ask rule or a PreToolUse ask. Everything else keeps the
normal decision. Node's auto mode denies every call (`mode.auto.unimplemented`) before this rule, so the rule never applies there.
After a PermissionRequest hook rewrote the input, `permission-input-recheck.ts` decides again (not in guarded mode): a deny
stays a deny, an ask is put to the user again (without running the hooks) only when a project ask rule asked or the new path is
anywhere under the memory root, and any other result lets the hook's answer stand. The root comes from the tool executor's `getMemoryRoot`; for a custom agent it is that agent's own root
(`core/src/runtime/methods/subagent.ts:470`).

### 1.5 Extraction

- Trigger: after a successful turn of a main-equivalent session (`core/src/runtime/methods/turn.ts:1096-1104`), unless the turn was
  an external-agent turn or carried `memoryExtraction: "skip"`. Fire and forget; the foreground answer does not wait. A Stop hook that
  prevents continuation does not end the turn differently: `shouldContinueAfterStopHooks` is false, `turn-stop.ts` completes the turn as
  a success and it reaches line 1101, so it schedules like any success. Only a prompt that a UserPromptSubmit hook blocks returns early
  (`turn.ts:666`), before any model reply, and schedules nothing.
- Gates inside `scheduleProjectMemoryExtraction` (`core/src/runtime/helpers/project-memory-extraction.ts:35-86`): not shutting down,
  `extractionEnabled !== false` (set to false only by the headless `-p` command, `cli/src/prompt-command.ts:277`, unless it runs the memory
  bench; zcode-rs creates the agent port only in the desktop app-server, so `-p` and the TUI never extract), root resolved, session store and file port present, a latest conversation message id exists.
  Remote workspaces extract like local ones (the CLI is on the remote host).
- Snapshot, taken at the schedule moment: Main's provider entries, the durable messages of the active branch cut at the turn's last
  message, the turn's model (`loopState.model`), the tool catalog without `ToolSearch`, a copy of `readFileState`, the shell selection.
- Scheduler (`core/src/memory/extraction.ts:79-175`): one running slot and one latest-pending slot (a new snapshot replaces the
  pending one). The cursor (a message id, in memory only) moves on success, on "Nothing to save", and on a skip; it does not move on
  error or abort. After a restart the cursor is empty, so the first extraction counts the whole history.
- Eligibility (`extraction.ts:62-77,231-300`): skip and advance when the new segment holds a Write or Edit tool part whose `file_path`
  resolves inside the root (success or not, `.md` not required); skip and advance when no non-meta user text part of at least 3 words
  exists (split on whitespace, parts judged one by one, synthetic and ignored parts excluded). Message count for the prompt counts
  conversation messages after the cursor; hidden reminder records do not count, interrupt markers do, and tool results inside an
  assistant message are not separate messages.
- Prompt: default body with `{{messageCount}}` and `{{existingMemories}}` (`extraction.ts:45-60`); the existing block lists the manifest:
  all `.md` files except `MEMORY.md` found recursively, the journal directory skipped, newest first, at most 200, first 30 lines
  parsed for `description` and `metadata.type` or `type`, one line each (`core/src/memory/recall/manifest.ts:16-77`). Override key
  `memory-extraction`.
- Loop (`core/src/memory/memory-agent-loop.ts:91-219`): at most 5 model requests; the 5th response's tool calls still run. Entries
  start as Main's provider entries plus the prompt as the last user message; each step is rendered by Main's own renderer, so the first
  request has Main's system, context prefix, history and tools, and only the prompt is new. Tools run through Main's scheduler with
  the permission mode `yolo`, a broker that denies every ask, and a clone of the read state. No retry; a throw ends the run.
- Policy (`memory-agent-loop.ts:221-374`), checked per call before execution. Unknown tool name: `<tool_use_error>` text. `Agent`, any
  `mcp__` tool, or a tool with network side effects: denied. Write and Edit: only a `.md` inside the root without sensitive segments.
  Bash: read-only commands (`isRuntimeReadOnlyBashCommand`, or the CMD rules when the shell may be cmd.exe) or a single non-recursive
  `rm` of absolute `.md` paths inside the root with no glob, redirect or env. `Read`, `Grep`, `Glob`: allowed. Everything else: denied
  with the two fixed texts. A denial goes back to the model as a tool result.
- Close: `shutdown()` aborts the running work and drops the pending one (`core/src/runtime/agent-runtime.ts:624`); a bounded drain of
  60 s waits for the abort to settle (`project-memory-extraction.ts:88-116`); `retire()` drains without a deadline.

### 1.6 Dream (manual `/dream`)

- Dispatch: input exactly `/dream` runs; `/dream` plus arguments is a usage reply; `/dreamer` falls through
  (`core/src/runtime/helpers/commands.ts:17-30`). The launch is its own turn (`core/src/runtime/methods/dream.ts:36-169`): input
  `model-only`, phase `dream`, the reply text (started, usage, or one of four skip sentences, `:217-236`) emitted as streaming events
  with a non-main `querySource: "dream"`, the turn completes without waiting for the run.
- Skips: memory off or no root (`disabled`) and remote workspace (`remote`) are only logged; another dream of this runtime running or the
  lock held (`lock_held`) and no model-io transcript newer than the last dream (`no_new_turns`) also write a journal skip row. Gate order
  and the session filter are in `project-memory-dream.ts:409-480` and `:72-90` (excludes the current session, non-main task types,
  incognito sessions without `memory`, other workspaces; matched by identity or resolved directory). The minimum is 1 session.
- Transcripts: `model-io-<sessionId>.jsonl` in `modelIoDir` (`debug` or `rollout` under the CLI storage); a file counts when its mtime
  is newer than the lock file mtime (`:724-748`, `core/src/memory/dream-lock.ts:55`). The prompt names the whole `modelIoDir` as
  `transcriptRoot`, so the model can read other projects' transcripts.
- Lock (`dream-lock.ts`, spec `specs/dream-lock-lease.md`): `.consolidate-lock` guarded by the directory lock of
  `packages/shared/src/node/atomicFileLock.ts` (`<file>.lock/owner-<token>.json`). Refused when a `succeeded` marker is younger than 1 h,
  or any other marker has a live pid and is younger than 7 days, or a marker without a usable pid (not the literal `0`) is younger than 1 h (section 6.5, correction 1). Otherwise writes
  `{pid, token, status: "running"}` (mode 0600) and sets the mtime to now. Success rewrites the marker as `succeeded` keeping that mtime
  and writes `.consolidated-at`. Failure unlinks a first lock or rewrites a prior one as `0` with its old mtime.
- Run: prompt is the default body (`{{memoryRoot}}`, `{{transcriptRoot}}`) plus a fixed tail with the tool constraint line and the
  session id list (`core/src/memory/dream.ts:35-57`), through the same loop and policy as extraction with 50 requests at most
  (`project-memory-dream.ts:50`). Every Write, Edit and `rm` of a `.md` is snapshotted to the journal before the tool runs
  (`collectDreamTouchedPaths`, `dream.ts:59-106`).
- Background task: registry type `local_dream`, events `BackgroundTaskStarted/Updated/Completed` with `taskKind: "dream"`, progress text
  per request and tool (`:260-300,655-690`); the panel can cancel it (`core/src/runtime/methods/background.ts:326`). Unless cancelled,
  completion enqueues a background notification with `originMeta.backgroundSource: "dream"` (`:300-308`), which opens a model turn that
  carries the summary and the changed files (`:692-715`).
- After success with touched files: the pending `memory_update` is set, the session's `readFileState` entries for those paths are
  removed (`core/src/runtime/helpers/project-memory-recall.ts:157-176`), so the next Edit needs a Read.
- Journal (`core/src/memory/dream-journal/*`, `CONTRACT.md`): one JSON per run, at most 30 runs and 10 skip rows, atomic writes,
  corrupt files renamed aside, before-snapshot recorded before the tool runs, failures never fail the run.
- Shutdown: `beginShutdown` aborts every dream, then `drainBackgroundDreams(60 s)` waits for them to settle before the stores close (`bootstrap/src/app/session-facade.ts:320`, `agent-runtime.ts:625`; section 6.5, correction 3).

### 1.7 Model requests

Everything below is a model request. The E2E replay matches request bodies by substring lists, not whole bodies
(section 3), and the desktop spec also compares the `# Memory` section and the index block to the fixtures text exactly.

| Request                 | Wire                                                          | Options                                                                                                 | System, messages, tools                                                                                                                                                                                          | Usage row `query_source` | Model-io record                                              |
| ----------------------- | ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------ | ------------------------------------------------------------ |
| Extraction, step 1 to 5 | Non-streaming `generateText` (the fixtures answer plain JSON) | Lowest reasoning level; max output `min(5000, model max)` (`core/src/model/auxiliary-model-options.ts`) | Main's system and context prefix and history, plus the prompt as the last user message; later steps append the assistant turn, tool results and batch attachments; tools are Main's catalog without `ToolSearch` | `project_memory_extract` | Not written (`skipTranscript`, `project-memory-agent.ts:69`) |
| Dream, step 1 to 50     | same                                                          | same                                                                                                    | same, with the dream prompt                                                                                                                                                                                      | `dream`                  | Written, `querySource: project_memory_dream`                 |
| Selector                | dormant                                                       |                                                                                                         |                                                                                                                                                                                                                  |                          |                                                              |
| Dream notification turn | normal streaming Main turn                                    | normal                                                                                                  | the background notice as input                                                                                                                                                                                   | `main_turn`              | normal                                                       |

The usage row is written per request, attributed to the scheduling session (`project-memory-agent.ts:183-203`). The two name
families differ on purpose: usage says `dream`, the request metadata says `project_memory_dream`.

### 1.8 Host surface

- `session/requestRuntimePreferences` answer: `memoryEnabled`, `memoryIndexAsContext` (both default false when absent).
- V4 command ACK and live telemetry fact carry an optional `memoryEnabled` boolean, filled from the session's frozen Host value
  (`bootstrap/src/zcode-protocol/v4-bridge.ts:2469`, `v4-gateway.ts:1014,1024`). The Host maps it to `memory_enabled` `"0"` or `"1"`.
- Slash catalog lists `dream` last of the five built-ins (`bootstrap/src/slash-command-surface.ts:13`).
- Snapshot `backgroundWorks[].kind` has the value `dream` (`packages/shared/src/zcode-protocol-v4/snapshot.ts:451`); a notification row has
  `backgroundSource: "dream"` (`rows.ts:149`).
- The Settings viewer (`specs/memory-viewer-v2.md`, `packages/services/src/memory/`) reads the files on disk in the Host. It lists only
  the top level, skips the journal directory, reads `.consolidated-at`. No protocol method of the agent is involved.

## 2. What zcode-rs has today

| Item                          | State                                                                                                                                                                                                                                                                                                                                                             | Gap                                                                                                                                                                                                                         |
| ----------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Host preferences              | `HostPreferences` (`protocol-zcode/src/subagent_config.rs:38-130`) asks once per root session and keeps `subagentRuntimeConfigEnabled` and `toolSearchMode`. Fork and side chat inherit through `Context::inherit_tool_search_mode` (`protocol-zcode/src/context.rs:207`).                                                                                        | No `memoryEnabled`, no `memoryIndexAsContext`.                                                                                                                                                                              |
| Gate flags                    | `features.memory` and `memory.use` parsed (`cli/src/config/merge.rs:294-312`, `config/mod.rs:81-83`). Used only for the custom agent root (`cli/src/assemble/mod.rs:756`, `agents/src/persistent_memory.rs:276`).                                                                                                                                                 | The Host master switch is ignored: a child memory root is offered with the switch off. Incognito is handled (`agents/src/spawn.rs:415`).                                                                                    |
| Root                          | `rust_cli_memory::project_root` finds the git root (`memory/src/project.rs`), used for the TUI directory under `.zcode/projects/`. The directory is one per process (`cli/src/assemble/options.rs:64`, `context/src/config.rs:45`).                                                                                                                               | No Node key (`<slug>-<hash16>` under `cli/memories/projects`). A process-wide directory cannot serve an app-server with many workspaces; this is the failure #665 removed.                                                  |
| `# Memory` text               | `prompts/system/memory_lean.txt`, rendered in `context/src/system.rs:158` when `memory_dir` is set. It is None on the desktop (`options.rs:58`, #665).                                                                                                                                                                                                            | The text differs from Node's in wording, in the type definitions, in the trailing slash of the path and in the instruction file name. Desktop needs Node's text. No `# Memory, notes and feedback` section exists anywhere. |
| Index announcement            | `Scope::auto_memory` (`context/src/rules_load.rs:117`) reads `<dir>/MEMORY.md`, truncates with `memory/src/entrypoint.rs`, announces kind `AutoMem` with the same label text as Node (`prompts/context/instructions_automem.txt`). Rule files reload at compaction.                                                                                               | Different truncation. No front matter or comment stripping. No `indexAsContext` block. No read-state seed. Root is the process directory.                                                                                   |
| Write boundary                | None. `policy` has no memory rule; `tools` stamps nothing.                                                                                                                                                                                                                                                                                                        | No allow rule, no `originSessionId` stamp, for the main root and for the custom agent root.                                                                                                                                 |
| Custom agent memory (rule 18) | Prompt, Write and Edit projection and the incognito gate are ported (`agents/src/persistent_memory.rs`, `spawn.rs:411-440`).                                                                                                                                                                                                                                      | Stamp and permission above; Host switch.                                                                                                                                                                                    |
| Extraction                    | Absent. Building blocks exist: `RequestOptions.non_streaming` (`kernel-api/src/model.rs:211`), side requests (`kernel-api/src/side_request.rs`), a post-turn session job with a model call (`session/src/goal_verify.rs`), the per-session `ReadFileState` with `fork` (`tools/src/file_state.rs:216`), `rust_cli_policy::is_read_only` (`policy/src/lib.rs:60`). | Scheduler, loop, policy, manifest, prompt, `QuerySource` variants, close handling.                                                                                                                                          |
| Dream                         | Absent. Building blocks: Node compatible directory lock (`fs/src/lock.rs:151,253`), model-io files in the same directory and naming as Node (`cli/src/assemble/model_io.rs`, `paths/src/lib.rs:315`), background work projection for bash, subagent and workflow (`protocol-zcode/src/fork/background_work.rs`).                                                  | `/dream` turn, run, lock marker, journal, `dream` background kind, notification, `memory_update` source, read-state invalidation. The catalog hides `dream` (`fork/slash_builtins.rs:19`, divergence 893).                  |
| Telemetry                     | ACK has `memory_enabled` but it is a constant false (`protocol-zcode/src/inbox.rs:63-93`). Live facts omit `memoryEnabled` (parity spec, "Conversation telemetry facts").                                                                                                                                                                                         | Both must carry the frozen Host value.                                                                                                                                                                                      |
| Prompt overrides              | None. Rust reads no file under `$HOME/.zcode/system-prompt/`. The removal plan has no row for it.                                                                                                                                                                                                                                                                 | At least the three memory keys (open question 1).                                                                                                                                                                           |
| Usage names                   | `QuerySource::node_name` feeds both the usage table and the request header (`kernel-api/src/model.rs:252`).                                                                                                                                                                                                                                                       | Node needs `dream` in usage and `project_memory_dream` in the request metadata.                                                                                                                                             |

## 3. The desktop E2E

Spec: `packages/desktop/test/e2e/conversation-session/context/conversation-session-memory.test.ts`, case file
`fixtures/cases/conversation-session/conversation-session-memory.json`, replay fixtures
`fixtures/upstream/conversation-session/conversation-session-memory.json` (15 fixtures). It seeds `features.memory: true`, `memory.use: true`,
one existing fact and index, a second project root for the viewer, and a custom agent profile with a `project` memory scope. Matching is
by `bodyIncludes`, `bodyExcludes` and `lastUserMessageIncludes`. A request that matches no fixture fails the run (every captured record
must carry a fixture id). The spec reads its two golden files from the Rust crate, `packages/rust-cli/crates/memory/tests/golden/` (copies of the Node fixtures `core/tests/fixtures/memory/`, slice 2).

| Turn (session)                               | Memory           | Requests the fixtures expect                                                                                                                                                          | Other asserts                                                                                                                                                         |
| -------------------------------------------- | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A: `E2E_MEMORY_WDIO_DISABLED` (session 1)    | off (switch off) | one title, one main request that must not contain `# Memory\n` or the index source text                                                                                               | Settings switch is off and persisted off; telemetry `memory_enabled` is `"0"` on `send_btn`, `message_completion`, `agent_step`; the Settings viewer sends no request |
| (switch on, viewer checks, new session 2)    |                  |                                                                                                                                                                                       | viewer: two projects, index chip `1/200`, preview, refresh, search (Host only)                                                                                        |
| B: `..._DEFAULT_BRANCH check` (session 2)    | on               | main with a `Bash pwd` tool call, then a final main. Both carry `# Memory\n`, the pointer sentence and the index line. Extraction: 2 words fail the 3 word gate, so no request        | telemetry `"1"`; the seeded fact file is not modified                                                                                                                 |
| C: `..._EXTRACTION <sentence>` (session 2)   | on               | main (no extraction marker in it), then extraction step 1 (Write of a new fact plus Read of `MEMORY.md`, two parallel calls), step 2 (Edit of the index), step 3 ("Nothing to save.") | the new fact has `node_type: memory` and `originSessionId` equal to session 2's id; the index is the old line plus the new pointer                                    |
| D: `..._EXTRACTED_DEFAULT check` (session 3) | on               | main with both pointers in the index block; no extraction (2 words)                                                                                                                   | none                                                                                                                                                                  |
| E: `..._CUSTOM <sentence>` (session 4)       | on               | parent main (tool call `Agent`), child main (Write into its own root), child final, parent final, then one extraction request that answers "Nothing to save."                         | child tools include `Grep`, `Write`, `Edit` and not `Read`; the child file has `node_type` and an origin that starts with `sess_subagent_`                            |
| (switch off while session 4 is open)         |                  |                                                                                                                                                                                       | the open session keeps memory                                                                                                                                         |
| F: `..._ACTIVE_AFTER_DISABLE` (session 4)    | on (frozen)      | one main request with `# Memory\n` and the index; 1 word, so no extraction                                                                                                            |                                                                                                                                                                       |
| G: `..._DISABLED` (new session 5)            | off              | one main request without memory text                                                                                                                                                  | none                                                                                                                                                                  |

End asserts: the seven main fixtures each match exactly one request; the `# Memory` section (from `# Memory\n\n` to `\n\n# Context management`)
equals `main-memory-default-index.md` with the root filled in; the index block (preamble, blank line, the `Contents of <root>/MEMORY.md`
source up to `\n</system-reminder>`) equals `main-memory-index.md`; neither `# agentsMd` nor `# claudeMd` appears; the pointer sentence appears exactly
once per request; no selector text and no `relevant_memory` text anywhere.

The related specs: `conversation-session-remote-memory-settings.test.ts` (Settings switch on a remote device, Host only, no agent) and the
manual review case `conversation-session-dream-background.test.ts` (`.../background/manual-review/pending/`, outside the gate; it
expects a `dream` row with a result, a model-io record with `querySource: project_memory_dream` and at least two `model_usage` rows with
`query_source = 'dream'`). `apps/zcode-cli/e2e/memory/` runs against Node's `createZCodeApp` and goes with Node; its scenarios are the
list for the Rust integration tests (section 6, slice 4).

Box result (slice 6, 2026-11-29): the spec passes on Rust (`ZCODE_E2E_AGENT_RUNTIME=rust`, 1 of 1) and on Node (1 of 1), all seven turns. The two hypotheses about turn A
that the first plan carried (a `# Memory` section from the zcode-rs auto-memory, and an empty `memory_enabled` in the telemetry report) did not need a fix: slice 1
gives the ACK and the live facts a `memoryEnabled` value, and since #665 the app-server offers no auto-memory section.

## 4. Design

### 4.1 Relation to the zcode-rs auto-memory

One mechanism, two profiles. The profile is chosen per process by `node_desktop`.

| Part                                                        | Auto profile (TUI, `-p`)                                | Project profile (desktop app-server)                                           | Shared code                                                                          |
| ----------------------------------------------------------- | ------------------------------------------------------- | ------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------ |
| Directory                                                   | `StoragePaths::memory_dir` of the git root, per process | `<cli>/memories/projects/<key>/memory`, per session                            | the slot `ContextRequest -> Option<MemoryRoot>` replaces `ContextConfig::memory_dir` |
| `# Memory` text                                             | `memory_lean.txt`                                       | Node's text constant plus the `memory-guidance` override                       | the section renderer                                                                 |
| Index read and format                                       | `entrypoint::truncate`                                  | Node's formatter (new, `memory` crate)                                         | the `AutoMem` announcement, delta and post-compact exclusion                         |
| Write allow rule, stamp, extraction, dream, update reminder | none                                                    | yes                                                                            | none                                                                                 |
| Gate                                                        | `ZCODE_DISABLE_AUTO_MEMORY`                             | Host switch and `features.memory` and `memory.use` and incognito and task type | none                                                                                 |

The TUI and `-p` behavior does not change. The profile is a closed enum on the root, so a TUI path cannot reach the extraction code and the
app-server cannot reach `entrypoint::truncate`.

### 4.2 Owners

| Fact                                                       | Owner                                                                                                                                                            | Writers                                                                                                                                           |
| ---------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| Host switch and `indexAsContext`, per root session, frozen | new kernel-api table `ProjectMemoryGates`, same shape as `ToolSearchModes` (`kernel-api/src/tool_search_mode.rs`)                                                | the Host reader of `session/requestRuntimePreferences`; fork and side chat copy (`Context::inherit_*`); a child reads its root; `forget` on close |
| Root of a session                                          | pure function in `memory` (`ProjectMemoryRoot::resolve(identity, workspace_path)`); the port `MemoryRoots` composes the gate, task type, incognito, storage root | none (derived)                                                                                                                                    |
| Index text and its read state                              | context crate (announcement) and tools `ReadFileState`                                                                                                           | the context load, at init and at the compaction boundary                                                                                          |
| Extraction state (running, pending, cursor)                | the session actor, one per session                                                                                                                               | the actor on a successful turn end; close                                                                                                         |
| Memory agent loop                                          | `memory` crate, generic over an `AgentHost` (the runtime's, built on query's `AgentRun`, which renders with Main's own `assemble`; section 6.4)                  | called by the actor's detached task                                                                                                               |
| Memory tool gate                                           | the policy is a pure function in `policy` (`memory_agent`), checked by the loop before a call runs and again by the runtime's `MemoryAgentGate` (section 6.4)    | none                                                                                                                                              |
| Dream run (`backgroundDreamRuns`)                          | the session actor                                                                                                                                                | `/dream` turn; cancel; close                                                                                                                      |
| Dream lock, marker, journal                                | `memory` crate over `fs::lock`                                                                                                                                   | the run only                                                                                                                                      |
| Pending `memory_update`                                    | the session actor                                                                                                                                                | the dream run sets it; the next context step takes it once                                                                                        |
| Memory files                                               | the files; Host viewer reads, nobody else caches                                                                                                                 | Write/Edit of main, child, extraction, dream                                                                                                      |

### 4.3 Event order

A turn, with extraction (one session):

```text
Host          session actor                      context / query loop            memory loop (detached task)
 | send ----> | start_turn                        |
 |            | root = MemoryRoots(session)       |
 |            | ensure_dir(root), log on failure  |
 |            |  -- build ----------------------> | system: Memory ... Context management, notes
 |            |                                   | announce MEMORY.md (read once), seed read state
 |            |  main loop -----------------------| Write/Edit memory file: allow rule, stamp
 |            | TurnFinished(Success)             |
 |            | schedule(snapshot) if: not ACP, not off-peak, not child, extraction on
 |            |   running empty -> spawn --------------------------------------> manifest scan, prompt
 |            |   running busy  -> replace latest pending                         transcript(history) + prompt
 |            |                                                                   request (non-streaming) x <= 5
 |            |                                                                   tools through MemoryGate
 |            |                                                                   usage row per request
 |            |   cursor moves on success / no-op / skip, not on error / abort
 | close ---> | abort token, drop pending, drain <= 60 s, then release stores
```

Dream (`/dream`):

```text
Host         session actor                                   detached run
 | /dream -> | dream turn starts (model-only input)
 |           | gate: root? local? no run in this session? transcripts newer than lock mtime?
 |           |   skip -> journal skip row, reply text, turn ends
 |           | acquire lock (dir lock, marker running)   journal begin
 |           | register task local_dream, BackgroundTaskStarted, reply "started", turn ends
 |           |                                           loop <= 50 requests, snapshot before each touch
 |           |                                           success: journal finalize -> pending memory_update,
 |           |                                                    drop read state of touched paths, marker succeeded,
 |           |                                                    .consolidated-at
 |           |                                           failure/abort: journal failed, restore marker
 |           | BackgroundTaskCompleted; notification turn unless cancelled
 |           | next request: memory_update reminder, once
```

Across sessions of one project: no shared state except files. Each session has its own extraction cursor and read state.

### 4.4 Idempotency and concurrency

- Two sessions, same project, extraction: both may run at once. Each loop uses a clone of its own session's read state, and Write and
  Edit check the file version, so a write over a file changed by the other session fails as a tool error and the model sees it. The last
  atomic replace wins. There is no cross-session extraction lock (Node has none).
- Index: each session reads it once at init and at compaction. A change by another session reaches a running session only at its next
  compaction or through its own Read.
- Dream: the lock marker plus the directory lock decide across sessions and across runtimes. The pid of the app-server is live for every
  session in it, so a second `/dream` in another session of the same app-server is refused as `lock_held`. The in-session check
  (`backgroundDreamRuns`) is separate.
- Mixed runtimes (Node and Rust on the same data directory): the marker JSON, the `0` restore form, the directory lock name and the
  journal JSON stay identical, so either runtime honors the other's lock and journal.
- Restart: the extraction cursor and the pending update are memory only, as in Node. After a restart the first successful turn counts the
  whole history in `~N messages`. A dream killed with the process leaves a `running` marker that is reclaimed when its pid is gone.
- A failed request, a denied tool or a missing root never fails the foreground turn.

## 5. Port rules

1. Gate: root exists only when all hold: frozen Host switch on, `features.memory`, `memory.use`, the incognito profile keeps `memory`, the
   session is main-equivalent, the agent has a storage root, the session's primary environment is local. Inheritance: fork and side chat
   copy the parent's frozen value; a subagent or workflow child gets no project root (a custom agent root follows its own rule).
   Main-equivalent in Rust: a root session, a fork, a selection side chat, the session that launched a workflow.
2. Root: Node's derivation, from the session's listing workspace key (`workspace_id ?? directory`, the key of `StoreQueries::session_workspace_key`), not the cwd, so an
   execution worktree and `/cd` do not move it. Directory creation is best effort and silent; the prompt names the root regardless.
3. Prompt: Node's guidance text and override, Node's section order. `# Memory, notes and feedback` is added after Context management and only
   whatever the gate says, with Node's `# Finishing work` before it, for the desktop app-server's main requests with the default prompt (Node
   `core/src/context/builder.ts:205-208` sends both for every main session that is not a workflow actor, "even without a Memory directory";
   the desktop E2E `conversation-session-total-tokens-reminder` needs the prompt to end with the notes text; the first draft said the
   Rust prompt could differ and no E2E asserts it, which was wrong). TUI and `-p` keep their own prompt. The `# Memory` section sits
   where Node puts it, directly before `# Context management`. Node itself puts the execution worktree notice between the two, and the
   desktop spec slices from `# Memory\n\n` to `\n\n# Context management` only for sessions without a worktree, so the notice is the one section
   allowed in between (this corrects the first draft, which forbade any section there).
4. Index: Node's formatter, read at init and at the compaction boundary, announced as `AutoMem` (and in the `indexAsContext` form when the Host
   asked), seeded into the read state with the partial flag exactly as Node; a read error other than not-found keeps the last announced text.
5. Write boundary: the allow rule and the stamp of section 1.2 and 1.4, for the main root and the custom agent roots, including the `updatedInput`
   recheck and plan mode.
6. Extraction: schedule, cursor, eligibility and policy as in 1.5. The request is Main's system and transcript plus the prompt, the model of the
   turn, non-streaming, lowest reasoning level, max output `min(5000, model max)`. Do not copy the goal verifier shortcut of an identity-only system
   block. The message count maps Node messages to Rust ones: assistant messages and human user messages count; tool result messages and
   attachment messages do not; interrupt markers count.
7. Memory tool gate: the policy of 1.5 on Rust names (`Read`, `Grep`, `Glob`, `Write`, `Edit`, `Bash`), with `rust_cli_policy::is_read_only` for Bash plus the
   `rm` rule. The deny texts are Node's. The loop runs with a read-state fork and no hooks, no hook events, no persistence, no UI rows.
8. Close and abort: close aborts the detached task and drops pending work; a late response is discarded and runs no tool.
9. Dream: all of 1.6 for the manual command. `/dream` joins the slash catalog (divergence 893) and `dream` joins `backgroundWorks` kinds. The usage name
   is `dream`, the request metadata name is `project_memory_dream`; extraction uses `project_memory_extract` for both.
10. Model-io: extraction requests are not recorded, dream requests are.
11. Telemetry: ACK and live facts carry the frozen Host value as a boolean, also when it is false.
12. Byte equality is required for everything the model or the Host reads as text: the guidance text, the notes section, the index (formatter and
    announcement), the extraction and dream prompts, the manifest lines, the update reminder, the deny texts, the skip sentences, the file names and the
    lock marker. For stamped files, byte equality is required for the shapes a model writes (flat scalar keys, one-line values, a `metadata` map); other
    shapes need semantic equality only.

## 6. Slices

Each slice merges alone and leaves the desktop on Node as the default. Under Rust the switch is off by default, so a half-ported state shows nothing
to a user. The desktop `memory` E2E can pass only after slice 4.

Goldens are produced by Node's real code. A one-off generator under `scripts/rust-cli/` (run as `pnpm exec tsx scripts/rust-cli/<name>.ts` from the
root; the nested workspace breaks a `--dir` exec) writes JSON under `crates/memory/tests/golden/`. The frozen files in `core/tests/fixtures/memory/` are copied
into the same crate in slice 2, because the Node tree and the desktop spec's path to them disappear with Node.

| #   | Slice                                                | Size | Crates and files                                                                                                                                                                                                                                                                                                                                                         | Acceptance                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| --- | ---------------------------------------------------- | ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Host switch, per-session gate, root, telemetry value | M    | `kernel-api` (`project_memory` table and `MemoryRoots` port); `memory` (`ProjectMemoryRoot`); `protocol-zcode` (`subagent_config.rs` answer, `context.rs` inherit, `inbox.rs` ACK, `telemetry.rs` fact); `agents` (child root gated by the switch); `cli` (`app_server.rs` wiring)                                                                                       | Unit: root goldens from Node for about 25 inputs (identity, spaces, unicode, trailing slash, `..`, Windows lower-casing, empty slug, long basename); answer parse (absent gives false, -32601 and -32020 give false, non-boolean refused); fork and side chat inherit, child reads root, close forgets; ACK and fact carry `memoryEnabled` true and false; child root absent with the switch off. Box run of the spec up to the telemetry check of turn A.                                                                                                                                                                                                                                                                                                                                                                       |
| 2   | `# Memory` text, notes section, index, overrides     | M    | `memory` (Node formatter, section texts); `prompts` (new text files, generated or checked against the Node constants); `context` (slot replaces `memory_dir`, section order, `indexAsContext` block, read-state seed, `/context` and post-compact exclusion use the root); `cli` (override loader for the three keys, incognito off-switch)                              | Unit: `main-memory-default-index.md` and `main-memory-index.md` equal the render; formatter goldens (front matter, HTML comments incl. nested and in code, exactly 200 and 201 lines, 25,000 and 25,001 units, CRLF, multi-byte, an over-long first line, empty); a differential test of the comment stripper against `marked` on a generated corpus; section order test (Memory directly before Context management); announcement test with and without AGENTS.md; compaction reread; seed with and without partial flag. E2E: turns B, D and F requests match.                                                                                                                                                                                                                                                                 |
| 3   | Write boundary: allow rule and stamp                 | M    | `policy` (the `memory.file.markdown` rule in the decision chain and in the `updatedInput` recheck); `tools` (Write and Edit stamp); `memory` (stamp function, sensitive segments, containment)                                                                                                                                                                           | Unit: the permission matrix of Node's `memory-file-permission` tests (root containment, case of `.md`, sensitive segments, journal directory, deny and ask precedence, plan mode, recheck after `updatedInput`); stamp goldens from Node for about 20 files (no front matter, broken YAML, `metadata` not a map, origin present or empty, CRLF, comments, long values, flow style); a child's own root. E2E: turn E child file assertions.                                                                                                                                                                                                                                                                                                                                                                                       |
| 4   | Memory agent loop and extraction                     | L    | `memory` (manifest, scheduler, eligibility, prompt, loop); `kernel-api` (`QuerySource` variants with the two name families, a model-io skip flag on the request); `session` (schedule on turn end, running and pending slots, close and drain); `runtime` (the `ScopedGate`, tool executor with a read-state fork); `model` (flag handling, non-streaming already there) | Unit: scheduler tests mirrored from Node (`core/tests` extraction cases: coalescing, cursor on success, no-op, skip, error, abort, boundary missing); eligibility and word count; message count mapping; policy cases mirrored from `memory-agent-loop.test.ts` including the CMD rules and the two deny texts; prompt golden `extraction-prompt.md` with a manifest; request-shape golden taken from a Node scripted run (system, tools, last user message, options, `non_streaming`); close aborts and a late tool call does not run; two sessions on one project. Integration (Rust): the scenarios of `apps/zcode-cli/e2e/memory` (headless gate not applicable, close during a blocked request, new session reads the new pointer). E2E: `conversation-session-memory` passes in the box on `ZCODE_E2E_AGENT_RUNTIME=rust`. |
| 5   | `/dream`                                             | L    | `memory` (prompt tail, touched-path observer, lock, marker, journal, `memory_update` text); `session` (command turn, run, task events, notification, cancel, read-state drop); `protocol-zcode` (catalog entry, `dream` kind in `backgroundWorks`, row origin); `prompts`/`context` (`memory_update` reminder source)                                                    | Unit: `dream-prompt.md` and `memory-update.md` goldens; lock scenarios of `specs/dream-lock-lease.md` plus a marker written by Node read by Rust and the reverse; journal JSON written by Node read by Rust and the reverse; skip sentences and reasons; session filter; `/dream x` usage and `/dreamer` fall through; read-state drop; cancel. E2E: run the pending `conversation-session-dream-background` once in the box.                                                                                                                                                                                                                                                                                                                                                                                                    |
| 6   | Gate, fixtures move, spec cleanup                    | S    | `packages/desktop/test/e2e/.../conversation-session-memory.test.ts` (golden paths), the copied fixtures, `specs/fork-rust-agent-parity.md`, `specs/fork-node-agent-removal.md`                                                                                                                                                                                           | Full desktop E2E gate on Rust in the box with the memory spec added to the curated list; the spec reads its goldens from the Rust crate; the parity section "No zcode-rs auto-memory on the desktop app-server" is rewritten to describe the two profiles; the removal row is marked done.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |

Order: 1, then 2, then 3, then 4, then 5, then 6. Slices 2 and 3 can run in parallel after 1. Slice 4 needs 2 and 3. Slice 5 needs 4 for the loop.

### 6.1 Slice 1 as built

- Host values: `HostProjectMemorySource` (`protocol-zcode/src/subagent_config.rs`) reads `memoryEnabled` and `memoryIndexAsContext` from the
  one per-root `session/requestRuntimePreferences` answer. `HostPreferences` keeps one cell per session generation, so the subagent gate,
  the tool-search mode and the memory switch share one in-flight request and one answer, as Node derives all startup fields from one
  response (a failed request leaves the cell empty and the next call asks again; a close removes the cell, so a request still pending at
  close fills an orphaned cell and a reopen asks afresh, as Node takes a fresh snapshot per cold materialization). The table is
  `ProjectMemoryGates` (`kernel-api/src/project_memory.rs`) with the same per-generation cell: a fork or side chat shares its parent's cell
  (`Context::inherit_host_preferences`), so it copies the parent's value or waits for the parent's pending read and never reads the Host on its
  own; a child reads its root; close forgets (`SessionScoped::released`). A non-boolean value fails the reply through the generated inbound
  schema, so the run that needed it fails, as in Node.
- Freeze: `Server::open_session` registers the session's generation (`ProjectMemoryGates::open`) in the open that makes it, and every open of a
  non-subagent session, not only the maker, awaits `ensure` before returning (cheap on a filled cell, concurrent callers share the one read), so a
  command that races the opener is not ACKed before the value is in (Node `resolveSessionStartupPreferences` at materialization). `ensure` and
  `inherit` only use a registered generation and never create one: a close between the open and the read, or a fork of a closed parent, leaves
  nothing for a reopen to reuse without a read. A read that fails is logged; the value then stays unknown (ACK `false`, facts omit the field)
  and the next ensure asks again. A subagent's child session does not read. The desktop test hosts of `crates/cli/tests` answer the request like
  the real Host does. Slice 2 must register (`open`) every session whose runs it gates that does not come through `Server::open_session`.
- Known differences (not changed): a fork or side chat still asks the Host under its own id for the tool-search mode and the subagent gate when the
  parent has no value yet (unchanged since the tool-search port; Node copies all startup fields from the parent), and the reverse request carries no
  `directorySessionId` for the cold resume of a child (Node sends it).
- Gate: `MemoryGate::is_open` combines the inputs of 1.1 and rule 1. `enabled()` is Node's `config.memory.enabled`: the Host switch only
  ever writes `false` (`runtime-config.ts` writes `memory: {enabled: false}` when off and nothing when on), so the product of the Host switch,
  `features.memory` and the incognito key is the value, and an on switch never turns a disabled feature on. Nothing reads `is_open` before
  slice 2: the type with its tests is here so that slice 2 and 3 do not re-derive it. The port `MemoryRoots` (gate plus root for a session)
  is also left to slice 2, whose first consumer defines which session facts (task type, workspace key, primary environment) it reads.
- Root: `ProjectMemoryRoot::resolve` (`memory/src/project_root.rs`), a pure function with 31 goldens from Node's own `resolveProjectMemoryRoot`
  (`scripts/rust-cli/project-memory-root-goldens.ts`, `memory/tests/golden/project-root.json`). The Windows goldens flip only
  `process.platform` (lower-casing of the key source); the path rules of Windows are not covered because the generator runs on POSIX.
  JS `trim` is reproduced (it strips U+FEFF and keeps U+0085, the opposite of Rust's `trim`).
- Wire: the ACK of an accepted command carries the session's value, `host_memory::stamp_ack` (a create names the new session in its result,
  every other command the envelope's session, as `v4-gateway.ts:2909`). Every live telemetry fact and model-request metrics fact carries it,
  `host_memory::stamp_facts`, called from `Live::write`. Both only read the table the open filled, so the first ACK and the first fact of a
  session already carry the real value and a replayed duplicate ACK carries the same one. Known difference: Node omits the ACK field for a
  session it has no record of; the Rust ACK always has the boolean (false then).
- Child memory root: `agents::persistent_memory::child_root` adds the Host switch to the existing gates (incognito, `features.memory`,
  `memory.use`, storage root). It reads the switch only for a child whose profile has a `memory` scope. A failed read counts as off for the
  child. The TUI and `-p` have no table and keep their behavior.
- Not in this slice: `query::run` does not `ensure` the table. Slice 2 adds that call beside the tool-search one, so a session whose open read failed asks again before its first request.

### 6.2 Slice 2 as built

- Port and owners. `MemoryRoots` (`kernel-api/src/project_memory.rs`) answers per request with a `ProjectMemory` (root, the Host's
  `memoryIndexAsContext`, the `memory-guidance` override). `ProjectRoots` (`cli/src/assemble/project_memory.rs`) implements it for the
  app-server; `PromptAssembler` asks it and keeps an open answer for the session until `session_closed` (Node freezes all of it at runtime
  creation); a closed answer is never kept, because the Host's value may not have been in yet. The TUI and `-p` have no port and keep
  `ContextConfig::memory_dir` unchanged (the auto profile); under the app-server `memory_dir` stays None as since #665.
- Gate. `MemoryGate::is_open` with `host` from `ProjectMemoryGates`, `feature` and `use` from `config.memory_enabled && config.memory_use`, a
  storage root, `main_equivalent` from `ProjectMemoryGates::is_root` (a fork and a side chat are their own root, a subagent or workflow
  child is not; a workflow actor is spawned by the same `agents/src/spawn.rs` path as a subagent, with `QuerySource::Subagent`, so the source check alone also excludes it) and a request whose source is `MainThread` or `Compact` without an agent id (a title, hook or other side request, and a
  subagent's compaction, get none). `local_primary` is true: the app-server refuses a remote primary at start (`Primary::LocalOnly`). Incognito
  without `memory` is decided by the assembler before it asks. A session that is not registered in the gates (`ProjectMemoryGates::registered`,
  set by `Server::open_session` and by `inherit`) gets no project memory; those are the internal helper sessions, which do not exist in Node's
  desktop agent either. No other session creation path needed an `open` call.
- Root. `StoreQueries::session_workspace` (directory and identity of the row or draft), then `ProjectMemoryRoot::resolve`. Not the request's
  workspace (an execution worktree runs elsewhere) and not `session_workspace_key` (its merged key cannot tell a path from an identity, and
  the slug differs). The cli storage root is the storage root itself when its last segment is `cli`, else its `cli` directory (Node
  `getCliStorageRoot`). The directory is created best effort once per session when the answer is first built; a failure is logged and the
  root is named anyway. A session whose row cannot be read gets no project memory.
- `ensure`. `query::run` calls `ProjectMemoryGates::ensure` beside the tool-search one, only for a registered session. Like the tool-search
  read it fails the run when the Host's preferences cannot be read (Node fails the runtime the same way; the two reads share one answer
  per session generation). A session whose open read failed asks again here, so the value is in before the first request and the rule file
  cache never holds a snapshot made without it.
- Prompt. `prompts/system/project_memory_guidance.txt` and `project_memory_notes.txt` are written by the generator from Node's constants
  (`composeMemoryGuidanceDefault("default-index")` and `buildMemoryNotesSection`), so they are never typed by hand; `crates/context` compares
  them and the rendered sections with Node's output. Substitution is `renderSystemPromptTemplate` (`/\{\{(\w+)\}\}/g`) as `texts::render_words`:
  `{{x{{memoryRoot}}` substitutes the inner name, `{{ memoryRoot }}` stays. Order in the session text: Memory, then the execution worktree
  notice if any, Context management, Working style, `# Finishing work`, `# Memory, notes and feedback`, Token budget. Finishing work and
  the notes are sent with every desktop main request (and its compaction request) that uses the default prompt, memory on or off, from
  texts written by the generator out of Node's constants. Rust's "Context management" and "Working style" sections joined by a blank line are byte for byte
  Node's Context management section (checked), so they stay. `/context` lists "Memory" (gate open), "Finishing work" and "Memory notes".
- Index. `rust_cli_memory::format_project_memory_index` is Node's formatter. The comment stripper is a port of marked 16.4's block lexer
  (`memory/src/blocks.rs`, regexes kept verbatim and run by `regress`, which has JS semantics), including the places where raw text is merged or
  dropped. Agreement with marked is tested on 79 hand-written cases and a seeded corpus of 700 mixes of block shapes next to comments
  (`scripts/rust-cli/project-memory-prompt-goldens.ts`; 6,000 cases under another seed were also compared once with no difference). Known
  differences: a cut that lands inside a surrogate pair (an index line with an emoji at exactly the cap) leaves U+FFFD where Node leaves a lone
  surrogate; inside a list item, positions are counted in characters and not UTF-16 units, which matters only for astral characters that
  feed nested link definitions; marked throws `Infinite loop on byte` on input no regex can consume, the port stops instead (no such input
  exists, `text` takes any line). Limits for a hostile or huge file, tested under a time limit: regress costs O(text length) for a successful
  match of the html pattern, which made a large index with a comment every few entries quadratic. A block that opens with a comment (up to
  three spaces, then `<!--`) is therefore matched without the regex: no alternative before the comment one can match there, so the
  pattern is the comment alternative alone, and a test compares the two on every comment start of the corpus. Matching a prefix of the
  text instead (an earlier attempt) is unsound for the definition, paragraph and setext patterns, whose optional tails and lookaheads
  read the cut as the end of input; the inputs that showed it (a repeated definition with a 5,000 character title, an underline followed
  by spaces to the cut, at 4 KiB and 64 KiB) are goldens from Node now. marked recurses without a limit and Node's index read reports a `RangeError`
  as unreadable, while here a nesting deeper than 48 levels makes the lexer give up and leave the text as it is, comments included (a
  known difference: Node would not announce the index at all).
- Announcement. The index is an `AutoMem` rule file at `<root>/MEMORY.md`, the last one, read when the rule cache misses (session start and
  each compaction boundary, as Node reads at context initialization and at each compaction). With `memoryIndexAsContext` the full
  announcement is `# agentsMd`, the instructions text, a blank line, then `# Project Memory (background context)` with the index and the
  footer; without instruction files only the memory block. The delta text after a change is the same in both layouts (Node's
  `renderInstructionDelta` takes no flag). A read or stat error other than not-found (Rust: any `EnvError` but `NotFound`) of the index or, on the desktop profile, of an
  instruction file keeps what was announced (Node `unreadableInstructionPaths`; the desktop profile loads through a recording file port,
  the TUI and `-p` still read such a file as absent):
  the path is remembered as unreadable and left out of the removed list. After a compaction the earlier announcement is gone from the
  window, so a held index that cannot be read abandons the whole reread, as Node's `rereadInstructionSources` does, and the previous snapshot
  is announced again; a changed index is announced with its new text. Node rereads when the compaction completes and Rust at the first
  request after the boundary (the rule cache keys on the boundary); the text of that request is the same, and nothing reads the files in
  between. Known difference: a directory at that path is an `Io` error here
  (kept) and `is_directory` in Node (removed).
- Read state. The announced index counts as read. `ReadSeed` (kernel-api) is implemented in `runtime/src/memory_seed.rs` over the tools'
  `ReadFileState`: the full text, the file's version as baseline, `partial` when the announced text differs from the file (so an index with
  a trailing newline is partial, as in Node), at every rule cache miss and never from `/context`. Known difference: Node's `seededFromContext`
  also keeps the record through a rewind; Rust has no such retain.
- Post-compaction exclusion and `/context`: `restore_exclusions` names `<root>/MEMORY.md`; the report lists the file as `AutoMem` and the two
  sections.
- Overrides. `rust_cli_memory::load_memory_overrides` reads `memory-guidance.md`, `memory-extraction.md` and `memory-dream.md` below
  `<home>/.zcode/system-prompt/` (home: `HOME`, then `USERPROFILE`, trimmed, then the system home), trimmed, empty ignored; any other key is
  not read (the row of the removal plan stays). The guidance override is read when a session's answer is first built, so it applies to new
  sessions as in Node. An incognito session without `systemPromptOverrides` ignores it. Extraction and dream bodies are loaded by the same
  call but have no consumer until slices 4 and 5.
- Not in this slice: the write rule and the `originSessionId` stamp (3), extraction (4), `/dream` (5), the telemetry value is slice 1's.

### 6.3 Slice 3 as built

- Where the code is. Slice 2 owns the `memory` crate, so the containment, the sensitive segments and the stamp are not there:
  `policy/src/memory_file.rs` (containment, segments, the rule as a step on the inner result), `tools/src/memory_stamp.rs`,
  `memory_stamp_yaml.rs` and `memory_stamp_fold.rs` (the stamp). `kernel-api/src/memory_files.rs` is the one new kernel-api file.
- Where the root comes from. `MemoryFileRoots` (session to memory directory, read by the policy gate and the file tools) and
  `MemoryFileRootTable`, which answers it. The assembly (`cli/src/assemble/mod.rs`) makes the table only where slice 2 installs the
  project memory port: the desktop app-server (`node_desktop` with the Host's gates), which runs on a local primary environment only
  (section 7; a TUI or `-p` run has no port and so no table). Its fallback is `ProjectFileRoots`, an adapter over slice 2's
  `ProjectRoots` (`open_root`, the same function the prompt uses), which answers per call from the live gate: the session is
  registered in `ProjectMemoryGates`, it is its own root (a root session, a fork, a side chat), the Host switch, `features.memory`
  and `memory.use` are on, and the listed workspace gives Node's root. So the write boundary is live exactly where the prompt names
  the root, with no second registry of sessions and nothing to forget at close. A subagent or workflow child has no project root; the
  agents crate registers a custom agent's own persistent root in the same table for the length of its run (a guard forgets it on
  every exit path), and an entry wins over the fallback. The runtime hands the table to the gate, the file tools and the agents, and
  forgets a session's entry at close. An incognito session that does not keep `memory` has no root, whoever holds one for it: the
  runtime gives the table its incognito check (`set_excluded`).
- Decision order. The rule is applied to the inner result of the decision chain, after the auto-base denial and before the outer
  chain (plan, dont-ask, no-prompt, classifier). A plain ask (the mode's, or the safety check that asks for any path with a `.zcode`
  ancestor, which every real root has) of a safe target becomes an allow. A deny, an ask rule, an always-ask and any call in auto mode
  stay as they were. The safety ask is why the rule must sit before the outer chain: under Node's plan mode the outer chain would turn
  that ask into the plan denial. A call on an extra machine, and any tool but Write and Edit, are not memory writes.
- A PreToolUse hook's ask. Node merges the hook into the static decision first and applies the memory rule after
  (`permission-flow.ts`, `hook-flow.ts`): the hook's ask only turns an allow into an ask (`hook.PreToolUse.ask`, which the rule
  keeps); over an ask or a plan denial it changes nothing, and the rule then allows the write. So for a memory file the rule allows,
  the hook's ask survives only where the static decision without the rule is an allow (yolo, or an allow rule), and not in default,
  acceptEdits or plan mode. `PermissionGate::hook_ask_applies` (default: true, an additive kernel-api method) answers that and the
  pipeline asks the user for the hook's ask only when it is true.
- Ask rules in plan mode (a general fix). Node checks a project ask rule before its plan gate, so the rule's ask is put to the user in
  plan mode, for every path. Rust's outer chain denied it with the plan text under the Node plan semantics; it now asks (an ask rule
  is treated like the asks the plan gate lets through). A whole-tool ask rule on Write over a memory file keeps its ask in plan mode.
- The recheck. `PermissionGate::recheck_updated_input` (default: none; an additive method on the kernel-api trait, so no
  implementor changes) is Node's `recheckPermissionHookModifiedInput`: the whole static decision of the rewritten input (mode, plan
  gate, dont-ask, rules, then the memory rule), and then Node's filter. A deny is a deny, with the decision's own text (the plan
  text in plan mode, the dont-ask text in dont-ask mode); an ask is put to the user again, without running the hooks, only when a
  project ask rule asked or the target is anywhere under the memory root (also a sensitive path or a name that is not lower-case
  `.md`); anything else lets the hook's answer stand. Yolo allows before any rule is read, as in Node's service. Not in guarded mode.
  This holds for every tool, with no memory table: a PermissionRequest hook that rewrites `Bash pwd` into `Bash touch x` is now
  denied in plan mode (before, Rust ran it). Node's deny also carries a rule id and a mode; Rust's tool error carries the text only.
- Read before write. `FileTools::auto_allowed` (Rust only, the rule that skips the read check when a permission rule already allows
  the write) is false for anything under the memory root: Node requires a Read before an existing memory file is overwritten, and the
  allow rule must not turn that off.
- The stamp. `stamp(content, resolved path, root, session id)` runs before the bytes are encoded in Write and in Edit, and the stamped
  text is what is written, kept in the read state, sent to the language server and recorded in the checkpoint. The session id is the
  tool context's session, `sess_<uuid>` for a root session and `sess_subagent_agent_<uuid>` for a child, the same strings Node
  writes. Nothing is stamped unless the path ends in lower-case `.md` and is under the root (a sensitive segment does not matter
  here, as in Node).
- Byte equality for the stamp. The Rust emitter reproduces `Document.toString()` for the shapes a model writes: top-level `key: value`
  lines and one `metadata:` block of the same lines, where a value is a one-line plain, single quoted or double quoted string, a
  boolean, a null or a plain integer. It reproduces the 80 column fold of `foldFlowLines` in UTF-16 units, the quoting a plain value
  needs, and the style of a replaced origin. Anything outside that set is declined and the file is written untouched (no stamp): a
  comment, a blank line, a flow collection, a block scalar, an anchor, a tab, a multi-line scalar, a double quoted escape other than
  `\"` and `\\`, a number that is not a plain integer, a nested map other than `metadata`, a fold that would cut a surrogate pair (a
  long run of characters outside the BMP in a double quoted value: Node writes a lone surrogate, which a Rust string cannot hold).
  Node stamps most of those, so this is the documented divergence on exotic input. Where Node reports a YAML error it also writes the file untouched, so declining is never
  stricter than Node on a broken file.
- Goldens. `scripts/rust-cli/project-memory-write-goldens.ts` (with three helper modules, run with
  `TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.memory-write-goldens.json pnpm exec tsx ...`) writes
  `policy/tests/golden/memory-file-permission.json` (90 inputs by 8 base decisions, Node's `targetsMemoryFile` too) and
  `tools/tests/golden/memory-stamp.json` (about 80 named files and 420 seeded cases, 418 stamped by Node, yaml 2.9.1). The tests
  require byte equality on every case marked as a model shape (218 cases) and "exact or untouched" on the rest (285 cases, most of
  them exact). The permission matrix runs through the real decision chain: each Node base decision is produced by the gate itself
  (default mode, a project ask rule, an always-ask tool answer, a deny rule, plan mode); Node's yolo and auto cases are covered by
  separate tests, since Rust's auto mode has its own fast path. Containment follows Node's `isContainedRelativePath`, also for a
  name that starts with `..\` on POSIX.
- Children. A child registers its root in `drive`, the only caller of the run loop, so a resumed child registers again for each run;
  between runs (parked) it has no entry. A guard forgets the root on a panic and on a cancelled run, and two children running at the
  same time have separate entries (tested).
- Known differences. (1) The rule judges the path the tool writes: Rust trims a path argument (`" /root/x.md"` is `/root/x.md`), Node's rule
  does not, so Node's rule would not have matched that string. (2) Node's `relative` check on Windows is not covered (the generator
  runs on POSIX). (3) The exotic shapes above. (4) A `\r` that is not part of a line break declines the file.
- Live path test. `cli/tests/project_memory_write.rs` runs a real `zcode-rs app-server --stdio` process with a recorded model: with the
  Host switch on, the model's Write of `<root>/database-test-policy.md` runs in default mode with no question and the file carries
  `node_type` and `originSessionId` (the session id); with the switch off, or for a name the rule does not allow (`notes.txt`,
  `skills/policy.md`), nothing is written and the turn waits at the question.
- What slice 4 needs. Nothing from this slice beyond what is built; the extraction and dream tool gates are separate `ScopedGate`s and
  do not use this rule (Node's memory agents have their own allow lists).
- Box: turn E ran in slice 6 (section 6.6).

### 6.4 Slice 4 as built

- Where the code is. `memory`: the manifest scan (`manifest.rs`), the prompt (`extraction_prompt.rs`), the gate and message count (`extraction_gate.rs`), the
  scheduler (`extraction_scheduler.rs`) and the loop (`agent_loop.rs`, shared with `/dream`). `policy/src/memory_agent.rs`: Node's tool policy. `kernel-api`:
  `memory_agent.rs` (the port between a session and the agent), `SideSource::ProjectMemoryExtract`, `RequestOptions::skip_transcript`,
  `provider::auxiliary_selection` (Node `auxiliaryModelOptions`, moved out of `TitleModel`, which calls it now). `query/src/agent_run.rs`: one run of the agent on
  Main's own request assembly. `session/src/extraction.rs`: the actor's side. `runtime/src/memory_agent.rs`: the host. `model`: `skip_transcript` keeps a request
  out of the model trace.
- Owner and event order. The session actor owns one `Scheduler` per session (the running slot, the one waiting snapshot, the cursor in memory). A turn that ended
  in `QueryStop::Completed` or `QueryStop::StopHookPrevented` of a main run that got a model reply, on a model that is not an ACP agent's (the model the loop ended on: the one the turn was launched with, or the user's after an off-peak takeover, which the loop reports through
  `QueryRequest::taken_over_model`, as Node updates `state.model`; the ACP check uses the launch selection, as Node checks the turn's driver; a model selected after the turn changes nothing), asks the port for the root (the gate of slices 1 to 3: a registered session that is
  its own root, switch, features, incognito, local primary), takes the snapshot (the history up to the last message, the view of the session, the turn's model, Main's shell directory of that moment and a copy of Main's
  read state) and offers it.
  The scheduler judges it when it starts to run, against the cursor of that moment: a Write or Edit of a file inside the root, or no human text block of three words,
  skips and moves the cursor on. A run is a detached task of the session's scope, not the actor's `job`: it makes no session busy, holds no queue and shows no row. Its
  end is one more arm of the actor loop, so the actor alone moves the cursor (success only) and starts the waiting snapshot. The diagram is in the header of
  `extraction.rs`.
- Eligibility and count. As section 1.5. A cursor that is not in the history scans no writes but counts and reads prose over everything (tested against Node on 19
  cases). The count mapping: assistant messages, human messages, background task notifications (Node's model-only turn triggers, which are not hidden reminders) and
  interrupt markers count; tool results, attachments, hook notes and other kernel notes do not. A turn that ended in `HookStopped` (a tool hook's stop) does not
  schedule, and neither does a prompt a UserPromptSubmit hook blocked (no assistant message follows it). A Stop hook that prevents continuation (`StopHookPrevented`)
  schedules as a success does in Node (section 1.5). Node's `memoryExtraction: "skip"` of an off-peak child turn needs no code: a subagent child is not its own root.
- The request. `AgentRun` builds each request with `assemble`, the function the main loop uses, so the tool search projection, the machine parameter, the tool flags
  and the history filters are Main's. The system comes from the context builder asked as for a main request (a side source would drop `# Memory`); the announcements
  it would add are dropped, so the first request is Main's last one plus the prompt. The catalog is Main's without `ToolSearch`, but the system is built for the full
  names. The model is the turn's, with the first reasoning level of its card and `min(5000, card limit)` as `max_tokens` (also as the provider patch input), `non_streaming`,
  `skip_transcript`, the source `project_memory_extract` (usage row and header), the session and the run of the turn that ended. Results of a round are one tool result
  message per call in the calls' order, then the tool's attachments. The prompt text and the existing-memories block are `prompts/system/project_memory_extraction*.txt`,
  written by the generator from Node's constant. The `memory-extraction` override is read from the home for each run (Node freezes it at runtime creation), and an incognito session that does not keep
  `systemPromptOverrides` reads none (Node drops the overrides from the config, `bootstrap/src/app/runtime-config.ts:149-151`).
- Policy. Node's rules per call before anything runs (`policy::memory_agent`, 136 cases from Node), with the catalog miss answered first. The runtime pipeline of the agent
  has its own gate (`MemoryAgentGate`, the same function again), no hooks, and a sink that answers no question. This replaces the "ScopedGate with two allow lists" of
  section 4.2: Node's agent checks before it runs, so a check at the loop is the closest port, and the gate is only the second wall. A Windows build denies every Bash call of
  the agent (Node's cmd.exe read-only rules are not ported); git is read-only only when its working directory is trusted in Node, here never.
- Read state and working directory. Node gives the agent `new Map(runtime.readFileState)` and `runtime.workingDirectory`, both taken at scheduling
  (`project-memory-agent.ts:90,97,163,173`). Here the port copies Main's table when the extraction is scheduled (`ProjectMemoryAgents::copy_read_state`: the
  session's table is forked under the key `<session>/memory-agent-N`, and dropping the last handle of the copy frees it, so a replaced or dropped snapshot leaves
  nothing). The copy is pinned (`ReadFileState::fork_pinned`): it is outside the 16-session limit, so it is not evicted while the run waits on the model
  and does not push a session of Main's out. The run's `SessionOps` answers `isolated_files()` with that key and the directory (the session's shell directory at scheduling). The file tools take the
  read-state key from it, the relative-path base of Read, Write, Edit, Grep, Glob and Bash is the directory, and Bash runs pinned there, so an agent `cd` leaves
  Main's shell alone. The policy (`AgentScope`) and the gate use the same directory, so a path is judged where it is written. Nothing the agent does reaches Main's
  table, and what Main reads during the run does not reach the agent's.
- Close. A close cancels the run's token, drops the waiting snapshot and refuses later offers; the actor does not leave before the task has ended or a snapshot waits (Node's
  `hasPendingWork` also keeps the session resident, and its runtime shutdown drains without a bound; a request blocked at the endpoint ends with the token here). A reply that arrives after the cancel runs no tool (the token is read after the reply and before the tools), and the
  loop does not send a request after it. The usage row of a request that ends after the close began is still written: the actor lives until the task has ended
  and takes `Request::RecordModelCall { kept: true }` while closing (Node writes the row before its abort check).
- Usage. One `model_usage` row per request, attributed to the scheduling session through the actor (`Request::RecordModelCall`, as MCP sampling), whatever its end. No agent
  execution telemetry (section 0).
- Goldens, all from Node's real code (`scripts/rust-cli/project-memory-extraction-goldens.ts` and its modules; the packages `contracts` and `dynamic-workflow` must be built
  once, see its header): the prompt on 9 inputs, the manifest scan over real directories (14 front matter shapes, the journal skip, symlinks, 205 files), eligibility on 19
  cases, 12 scheduler scripts with deferred executions, the policy matrix (136 calls) and the request shape of `runMemoryAgentLoop` with a fake model on two catalogs (the request fields and the tool results, not the whole system text and messages,
  which are Main's own and covered by the Main request tests). The
  frozen `extraction-prompt.md` is compared too.
- Spec corrections in this slice: section 4.2 (the loop and the gate, above); section 6 row 4 (`QuerySource` gets `ProjectMemoryExtract` only, the `dream` usage name and the
  `project_memory_dream` request name come with slice 5; the model-io flag is a request option); section 1.5 (the snapshot reads the tool catalog when the run starts and
  not when it is scheduled; a Stop hook prevent schedules like a success; `extractionEnabled` is the headless command's switch).
- Known differences. (1) The tool catalog is read when the run starts, not at scheduling (a tool added in between would show; accepted). (2) Manifest entries of
  one modification time keep the order of a case-insensitive name sort, not ICU `localeCompare`; a duplicate key in a front matter is not an error here. (3) The
  override is read per run. (4) Telemetry is a log line (Node has no protocol event for it, and the E2E does not depend on it). (5) A Windows build denies the agent's
  Bash and git is never read-only (above).
- The desktop `conversation-session-memory` E2E (turn C) ran in the box in slice 6 (section 6.6); its requests match by `bodyIncludes` strings that the integration test of
  `cli/tests/project_memory_extraction.rs` also checks.

### 6.5 Slice 5 as built

Written before the code, from the Node sources of section 1.6 read again line by line. Where this section and 1.6 differ, this section is the corrected one and 1.6 was edited to match.

- Corrections to 1.6.
  (1) The lock rule is not about `running` markers only. A marker whose status is not `succeeded` (a `running` one, one without a status, a legacy bare number, an empty or
  unparsable file) blocks when its pid is live and it is younger than 7 days (`dream-lock.ts:91-99`). Beyond that, a marker without a usable pid (`!pid`) that is not the
  literal `0` blocks while it is younger than 1 hour (`:100`). Liveness is `kill(pid, 0)`: a pid of 1 or less, or not a safe integer, is dead; `EPERM` is live (`:42-50`).
  (2) `failedDreamLockTokens` is process wide (`:9`), not per session. A token enters it when the restore after a failed run throws, and a later acquire over the marker
  with that token ignores the "live and fresh" rule. Entries of another path's marker are dropped on each acquire.
  (3) Shutdown is not a drain that waits for the run to finish. `beginShutdown` aborts every dream's controller at once (`agent-runtime.ts:625`), then
  `drainBackgroundDreams(60 s)` waits for the aborted runs to settle (they write their terminal event, restore the lock and journal `aborted`). A dream stopped this way
  ends `cancelled`, enqueues no notification, writes no `.consolidated-at`, and a `/dream` after the shutdown began fails (`launchManualProjectMemoryDream:120`).
  (4) The `memory_update` reminder is taken at every request collection of a main turn (`turn-loop.ts:427`), once. A dream that ends during the first request of a turn
  reaches the next request of the same turn. A failed write of the reminder puts it back unless a newer one exists.
  (5) Commit order in `runDreamConsolidation:545-570`: abort check, journal finalize `succeeded`, then (when files were touched) the pending update is set and the read
  state of the touched paths is dropped, then `writeDreamConsolidatedAt`. When that throws (the lock owner changed) the `catch` finalizes the journal again as `failed`
  with `commit_failed`, restores the lock if it is still ours, and the run is `failed`; the pending update stays set.
  (6) A completed dream is `resultPending` in `backgroundWorks` (`product-projection.ts:5718-5724`, and the E2E waits for it), not terminal-and-gone. Its title is the
  first line of the summary (at most 120 UTF-16 units), `Dream completed` when the summary is empty, `Dream cancelled` or `Dream failed` otherwise. While it runs the title is
  the last activity (`Model request N…`, or the tool name and its first target, at most 120 units). A cancel request flips `cancellable` to false at once.
  (7) An ACP external agent's turn refuses `/dream` (`turn.ts:424-436`, `externalAgentTurnRefusal`), with or without arguments and whether or not memory is on, before the
  launch is looked at. Rust fails the turn with the same words (`ACP agent <id> runs only interactive chat turns; /dream need a ZCode model. Switch the model to
continue.`) before the port is asked anything.
  (8) The model-io directory is `debug` for a development runtime, `rollout` otherwise (`getModelIoDir`). A Rust and a Node build on different settings look in
  different directories and see no transcripts of each other; this is Node's own behaviour for two runtimes and is kept.
- Where the code is. `memory`: `dream_text.rs` (prompt, command parse, reply and notification texts, the update text, activity labels), `dream_lock.rs` (marker, lease,
  process wide failed set), `dream_journal.rs`, `dream_sessions.rs` (the session filter), `ids.rs` (the injected id source for tokens and run ids; the kernel builds no
  uuid), `agent_loop.rs` (`run_agent_loop_in_place`, `request_started`). `policy/src/memory_agent.rs`: `dream_touched_paths`. `kernel-api/src/dream.rs`: the port types
  (`DreamAdmission`, `DreamSlot`, `DreamOutcome`, `DreamWork`, `MemoryUpdates`, `DreamSource`), the dream half of `ProjectMemoryAgents` (`dream_admit`, `dream_run`,
  `dream_abandon`), `KernelEvent::DreamWork`, `StoreQueries::dream_sources`, `SideSource::ProjectMemoryDream` with `request_name`. `node-store/src/dream_sources.rs`.
  `fs`: `set_file_modified`, `rename`, `regular_file_modified`. `kernel-api`: `KernelEvent::DisplayReply` (with its `QueryEvent`), `ContextBuilder::attachments_unsaved`. `query/src/agent_run.rs`: `skip_transcript` is a spec field. `runtime/src/memory_dream.rs`: the host. `session/src/dream.rs`: the
  actor's side. `protocol-zcode`: the catalog entry, the `dream` work in `backgroundWorks`. `context`: the `memory_update` reminder. `cli`: the model-io directory and the
  reminder table (`assemble/mod.rs`, `assemble/model_io.rs`). `prompts/system/project_memory_dream*.txt`, `project_memory_update_*.txt`: written by
  `scripts/rust-cli/project-memory-dream-goldens.ts` from Node's code, so the dashes in them are Node's own.
- Owner and event order.

```text
Host            session actor                              runtime (port)                   detached run
 | /dream ----> | start_human_turn: command "dream"
 |              |  turn task: dream_admit(session, running_here) ------------------------->
 |              |       root? (gate)      none: Skipped(disabled)      log only
 |              |       a run here        Skipped(lock_held)           journal row lock_held
 |              |       sessions (store) x model-io mtime > lock mtime  none: Skipped(no_new_turns) journal row
 |              |       lock (dir lock + marker running)  held: Skipped(lock_held) journal row
 |              |  <- Admitted(slot) or Skipped(reason)
 |              |  turn commits nothing; the reply ("started" or the skip sentence) is KernelEvent::DisplayReply, a row of the turn
 |              | turn ends (success): slot handed to the actor
 |              |  actor: register run (task id dream-<uuid>), KernelEvent::DreamWork running (cancellable, "Consolidating project memory…")
 |              |  spawn --------------------------------------------------------------------> journal begin
 |              |                                                                               loop <= 50 requests, snapshot before each touching call,
 |              |                                                                               progress label per request and call, usage row per request ("dream")
 | cancel ----> |  token.cancel(), DreamWork running, cancellable false                         abort: journal failed(aborted), lock restored
 |              |                                                                               success: journal finalize, pending memory_update set,
 |              |                                                                                  read state of touched paths dropped, marker succeeded
 |              |  <- Outcome
 |              |  DreamWork completed|failed|cancelled; notification (not when cancelled) as a `next` notice -> a model turn
 |              | next request: memory_update reminder, once
 | close -----> |  cancel every run, wait <= 60 s for them, then release the session
```

One owner per fact. The run table (`task id -> token, task`) is the actor's; the turn only hands over a slot. The lock marker, the journal and `.consolidated-at` are the
run's alone (the `memory` crate over `fs::lock`), exactly as Node. The pending update is a table in kernel-api (`MemoryUpdates`) that the run sets and the context step
takes once; Node keeps it on the runtime, and the table is the same fact for a session whose context is built outside the actor.

- The command and its reply. Node marks the input `model-only` and streams the reply as `ModelStreaming` and `ModelComplete` with `querySource: "dream"`; it never
  touches `messageHistory` (`dream.ts:59-71,175-209`). The cold rebuild reads stored messages only: `TurnStarted`, `ModelStreaming`, `ModelComplete` and `TurnComplete` are
  `TRANSCRIPT_DERIVED_EVENT_TYPES` (`transcript-hydration.ts:728-751`), so a reload shows nothing for the dream turn. Rust matches all three: the turn commits no message, so no
  user row, no history and no later model request carries the command or the reply; the reply is `KernelEvent::DisplayReply`, projected as an assistant row of the turn like
  a blocked prompt's input row is (`PromptBlocked`), not stored, and gone after a rebuild from the stored view. The held SessionStart context is not committed by this
  turn either (`turn.ts` returns from the dream branch before `commitPendingSessionStartContext`), so the next real input writes it.
- Session filter. The store gets one query (`StoreQueries::dream_sources`): the rows of the shared index that are not deleted and not purging, with their task type,
  workspace id, directory and incognito profile. The filter is Node's `selectProjectDreamSessions` over those rows (`dream_sessions.rs`). A NULL task type counts as main.
  Directories compare after path normalisation as `resolve` does for absolute paths; Node resolves a relative directory against its own process directory, and a row
  stores an absolute one, so nothing differs in practice.
- Model-io. The runtime is given the directory the app-server writes model-io files to (`StoragePaths::model_io`, the mode of `assemble::model_io`); in the test mode the
  writer is off, and the directory is the production one. A dream request is recorded (`skip_transcript` false) with the request name `project_memory_dream`; the usage row
  says `dream`. `SideSource::ProjectMemoryDream` carries both names (`node_name` stays the usage name, `request_name` is new).
- Lock and journal interoperate with Node in both directions. Node writes, Rust reads: every marker form of the golden is read with Node's decision. Rust writes, Node
  reads: the bytes of the marker (`{"pid":N,"token":"…","status":"running"}`, then `succeeded` with the key order kept, then `0`) and the journal JSON (compared as parsed
  values; Node's `parseRun` ignores key order) equal Node's for the same script, and the parse corpus gives the same accept and reject. The journal goldens hold the files
  Node wrote, so a Rust reader is tested on them. No test runs both runtimes against one directory in one process; the byte and parse equality is the interoperability proof.
- Goldens, all from Node's real code (`scripts/rust-cli/project-memory-dream-goldens.ts` and `project-memory-dream-lock-journal.ts`; same prerequisites as slice 4): the
  prompt on 9 inputs, the command parse on 14, the reply texts, the notification and update texts, the activity labels, the touched paths on 31 call scripts, the session
  filter, the 27 marker forms of the lock (acquire, success, restore) plus the stale owner, and the journal scripts (learned, nothing, failed, skip rows and their cap, the
  total cap, an interrupted run, the parse corpus). Process ids are symbols in the files (`$SELF`, `$PARENT`, `$DEAD`) that each test replaces with its own.
- Close and teardown. A close cancels the run and waits up to 60 s. When the wait ends the actor only stops waiting: the run's task is not aborted, as Node's promise runs
  on (`project-memory-dream.ts:343-365`). A Rust task, unlike a promise, belongs to its session's task scope, and the scope aborts it when it closes or drops. The run
  therefore carries a drop guard on the slot (`SlotGuard` over `RestoreOnDrop`, armed at admission, disarmed by the run's own end or by `dream_abandon`) that
  gives the lock marker back when the slot is dropped unused: a run aborted mid-way, a run task never polled, a spawn the scope refused. The next dream is not refused for 7 days. What a dropped run cannot do is what Node's promise could still do after the process-level wait: finish and commit.
- Known differences (each one still true after the review fixes). (1) The request catalog of the dream is Main's catalog as of the run's start, where Node reads the tools
  later (as slice 4). (2) The labels and titles cut at 120 UTF-16 units on a character boundary; Node's `slice` can cut a surrogate pair in half, which a Rust string cannot
  hold. (3) A Windows build denies the agent's Bash (as slice 4), so its dream can only write with Write and Edit. (4) The remote-workspace skip sentence is in the table of
  replies but no path reaches it: the desktop app-server of Rust holds local primary environments only (`Primary::LocalOnly`), and a session with a remote one has no memory
  root, so it answers `disabled`. (5) Agent execution telemetry is a log line, as in slice 4. (6) The journal reads a date with the ISO forms it writes, where Node's
  `isIsoTimestamp` accepts whatever `Date.parse` does; a text outside them is a corrupt file, renamed aside, which Node does for a text `Date.parse` refuses. (7) The recall
  bookkeeping Node clears with the read state (`memoryRecallState`) does not exist: recall is dormant (section 0). (8) A session whose first input is `/dream` keeps its
  placeholder title; Node seeds the title from the typed text (`events.ts:672-675`) and Rust commits no message to seed it from. (9) A launch whose store or lock read fails ends
  the command turn with the error's own text. Node wraps the error as "Dream failed" with the error as its cause (`turn-errors.ts:126-164`); the banner takes the cause's text
  (`error-payload.ts:291-296`), so the user reads the same text, and the wrapper's words are not shown here.
- Review round 1 (PR 671). Fixed after review: a journal timestamp with a multi-byte character in its offset panicked after the lease was taken (parsed on bytes now);
  the 60 s wait aborted the run and left the marker (the wait only stops, and a drop guard restores the marker); the command and the reply were committed messages (they are
  not, above); a `memory_update` taken for a request whose attachments could not be stored was lost (`attachments_unsaved` gives it back, a newer update wins); the
  dream entry vanished on a projection rebuild (it is carried over); an ACP model got the disabled sentence (it gets Node's refusal); the lock tests ran without a Unix gate;
  the held SessionStart context was written by the dream turn; a directory named like a transcript counted as one (the gate wants a regular file).
- Review round 2 (PR 671). An interrupt that lands during the admission ends the turn as interrupted before anything starts, and the turn's end gives the slot back (Node
  checks the abort after the launch, `dream.ts:82`). The reply shows in the TUI and in `-p`: Node's CLI submits the raw `/dream` and prints the turn's response
  (`command-center/create.ts:239-247`), so the TUI has a `/dream` command that submits the line (the session answers arguments with the usage sentence) and shows
  `DisplayReply`, and the print mode writes it like assistant text; neither stores it. A structured `/dream` (content blocks) holds the SessionStart context like the
  typed one. The slot guard replaces the first-poll guard of round 1.
- Tests. Seen failing before the code: the 24 memory tests and the policy test of the pure parts (text, command parse, lock, journal, session filter, touched paths) were
  committed as failing stubs first. Of the review round: the multi-byte offset (a panic), the dropped run's marker, the sixty-second wait, the four dream-turn tests that
  asserted the old committed reply, the unsaved attachment batch, the rebuild, the ACP refusal, the held SessionStart context and the directory transcript were each seen
  failing before their fix. The assertion that the next main request carries neither the command nor the reply, the context-side give-back and the projection of the
  display-only reply passed on first run (they were written after the plumbing they check).
- The box E2E `conversation-session-dream-background` (pending, in `manual-review/pending`, skipped in the suite since the 4.0.0 sync) ran once in slice 6 (section 6.6).

### 6.6 Slice 6 as built

Written after the box runs (OrbStack Linux box, `zcode-e2e-box`, one spec per invocation, source 2026-11-29 at fork `cd9782fe1` plus this slice). The Rust binary was built in the box
from the same tree; the runtime log of each run shows the zcode-rs agent.

| Spec                                                          | Rust               | Node               |
| ------------------------------------------------------------- | ------------------ | ------------------ |
| `context/conversation-session-memory`                         | 1 of 1 passed      | 1 of 1 passed      |
| `context/conversation-session-instruction-file-delta`         | 0 of 1 (see below) | 1 of 1 passed      |
| `manual-review/pending/conversation-session-dream-background` | 0 of 2 (see below) | 0 of 2 (see below) |

- Memory spec. It passes on both runtimes without a code change, so the seven turns, the telemetry values, the extraction requests, the child agent's own root and the
  frozen session of turn F are all as Node. The spec reads `main-memory-default-index.md` and `main-memory-index.md` from the Rust crate
  (`packages/rust-cli/crates/memory/tests/golden/`, byte-equal to the Node fixtures, checked with `cmp`). It is added to the curated gate list of
  [fork-rust-agent-parity.md](fork-rust-agent-parity.md), as `context/conversation-session-memory` (the list's other entries sit directly under `conversation-session/`).
- Dream spec. It fails the same way on both runtimes, at the first UI step: the test id `v4-composer-background-work-trigger` does not exist, because the 4.0.0 sync took
  upstream's composer status capsules in place of the status panel (the skip comment in the file says so). The second case then fails at `Dream panel did not reach running`,
  which also needs that panel. On Rust the app-server did run the command: the transcript shows `Dream started in background` and the Rust log has `memory.dream.run.started`
  (trigger `manual`, one session) followed by `memory.dream.run.skipped` (reason `lock_held`) for the second `/dream` while the first still ran. The run was cut off by the test's
  teardown, so the box shows no completed dream. Decision: the case stays in `manual-review/pending` and stays `describe.skip`. It cannot pass on either runtime until the capsules
  show a Dream row; the Rust side of `/dream` is covered by the `memory` and `session` tests of slice 5.
- Instruction file delta spec. It fails on Rust only, at IFD02 (`expectDeltaBeforePrompt`), and the cause is not memory. The first full announcement on Rust lists two files, the
  repository's own `/workspace/AGENTS.md` and the test project's `AGENTS.md`; on Node it lists only the project's. The test starts a `git init` in the project so that the search stops
  there. Node's `findInstructionFile` (`adapters/src/context/index.ts`) walks up from the working directory, takes the first match and stops at the nearest git root. The Rust loader
  (`context/src/rules_load.rs`, `Scope::startup`) loads every ancestor's file up to the filesystem root and only knows git worktrees. The test's expected path is the first file of the
  announcement, so on Rust it names the box's repository file, and the cold-resume delta names the project's. Not changed here: matching Node means a rule about which ancestors
  load (nearest file only, stop at the git root) for every desktop session, which is a design decision for the rules loader and not a memory change. The file `rules_load.rs` has not
  changed since #382, so this is not new with slice 2. Resolved afterwards by the user decision of 2026-11-29: the desktop app-server follows Node's lookup, the TUI and `-p` do not
  ([fork-rust-agent-parity.md](fork-rust-agent-parity.md), "Project instruction file lookup on the desktop app-server"); the spec passes on Rust after that change.

## 7. Decisions (2026-11-28)

All four follow Node's code or are technical, so they were taken without a user question:

- Overrides: (a), only the three memory keys; the other five get a removal-plan row.
- Dream transcript root: (a), the whole `modelIoDir`, as in Node.
- Remote or non-local primary environment: (a), no project memory, as Node's `runProjectMemoryDream` and the extraction gate return early on `isRemoteWorkspace()`.
- Byte equality on exotic input: (a), exact on the shapes models write, with goldens, a differential corpus and a documented divergence.

The options considered:

1. System prompt overrides. Rust reads nothing under `$HOME/.zcode/system-prompt/`, and the removal plan has no row for it. The memory port needs the keys
   `memory-guidance`, `memory-extraction` and `memory-dream`.
   - (a) Read only those three keys in slice 2 and add a removal-plan row for the other five (recommended). The Settings page keeps working for the memory
     keys; the other five stay ignored on Rust until that row is done.
   - (b) Read none. The three memory overrides are silently ignored on Rust.
   - (c) All eight keys now. The Rust prompt is its own text, so five keys have no one-to-one section to replace; this grows the work well beyond memory.
2. Dream transcript root. Node names the whole product-wide `modelIoDir` as `transcriptRoot`, and the read-only shell can read any file, so the model can see other
   projects' transcripts.
   - (a) Same as Node (recommended for parity; the dream request body matches).
   - (b) Build a per-run directory that links only the selected sessions' files and name it as `transcriptRoot`. Removes the cross-project reach, changes the path in the
     prompt, needs cleanup on every exit path.
3. Remote or non-local primary environment. Node's remote devices run their own agent with their own memory root, and `fork-agent-runtime-selection.md` rule 6 keeps those on
   Node. A Rust session could still run with a remote execution environment.
   - (a) Offer no project memory there (recommended; matches rule 1 above; Write and Edit would otherwise reach the remote disk, not the agent's storage).
   - (b) Route the memory root's file access through the local machine for such sessions, as the auto-memory index read does. More code, and the model's Write
     tool is not local-machine bound today.
4. Byte equality for exotic input (rule 12). The stamp needs a YAML round trip like the `yaml` package, and the index needs the block lexing of `marked`.
   - (a) Exact on the shapes models write, goldens plus a differential corpus for the rest, documented divergence on exotic input (recommended).
   - (b) Exact on any input: a YAML serializer and a Markdown lexer compatible with those two libraries. Large, and the gain is files nobody compares byte by byte.
