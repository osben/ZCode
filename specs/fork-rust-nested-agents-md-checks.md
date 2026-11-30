# zcode-rs: nested AGENTS.md as Node delivers it, checks

Part of [fork-rust-nested-agents-md.md](fork-rust-nested-agents-md.md): the rules (N1 to N12), the state owners, the event
order and the interfaces are there. This file has the acceptance cases, what Rust still does differently, what was checked
and found equal, and how it is verified.

## Acceptance cases

Goldens: `crates/context/tests/golden/nested-agents-md.json`, written by `scripts/rust-cli/nested-agents-md-goldens.ts`
(scenarios in `nested-agents-md-scenarios.ts`) with Node's real `appendNestedInstructions` (the executor step), the
real history probe and the real file system adapter. The root is the fixed path `/tmp/nested-goldens` (`C:\r` for win32),
because the reminder carries absolute paths and a budget edge depends on their length. Each case gives the files, the
history, the calls of one batch and the exact text Node ends with. The Rust test `nested_node_golden_tests.rs` replays
every case and compares the final result text, and checks the budget table against the Node handlers' own
`resultBudget` blocks, which the generator reads. Run from the repository root:

```text
TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.nested-goldens.json \
  pnpm exec tsx scripts/rust-cli/nested-agents-md-goldens.ts
```

The nested part of the older `instruction-sources.json` golden was removed; this golden replaces it.

A1. One nested file after a Read; the root file and the startup sources are not delivered; a touched file is not
delivered again.
A2. Two levels: deepest kept first under budget, emitted root first.
A3. A 16 KiB file is whole; 16 KiB plus 1 is cut with the notice, also inside a 3-byte character.
A4. CRLF to LF, trailing newlines removed, U+0085 and a BOM kept, a lone `\r` kept, an empty file delivered.
A5. GBK, GB18030, UTF-16LE (with BOM), a NUL byte, a BOM plus a NUL byte, and a file with more than 30 percent control
bytes (skipped).
A6. A body that contains `<system-reminder>` and `</SYSTEM-REMINDER >` is escaped, and the byte budget counts the
escape.
A7. Result budget: a reminder that does not fit leaves the result unchanged; the deeper file fits and the broader one is
skipped; 64 KiB of visible nested bytes from history delivers nothing new.
A8. Dedupe: a marker in a visible result, a full Read of the file, a range Read, a failed Read, a `FILE_UNCHANGED`
result and an error result with a marker. Case folding of the history key on darwin and win32.
A9. Triggers: Glob and Grep with a file path, a directory path, no path (live cwd) and a path outside the root; Bash with
a live cwd below the root.
A10. Incognito, a missing directory, a stat error and a read error return the result unchanged
(`nested_node_assembler_tests.rs`).
A11. Two calls of one batch deliver a shared file once; a streamed call that finished before the assistant message
still blocks the second delivery (`executor_nested_tests.rs`, `nested_node_assembler_tests.rs`, and the golden's batch
cases).
A12. The UI event carries the raw output; the committed result carries the reminder (`executor_nested_tests.rs`); the
cold projection hides it (`projection/nested_reminder_tests.rs`).
A13. TUI and `-p`: the `nested_memory` attachment is unchanged (the existing `nested_tests.rs` and the TUI cases of
`rules_*_tests.rs`); the desktop produces none (`rules_sources_tests.rs`).
A14. Compaction: with a boundary, entries before it do not count, and the file is delivered again
(`nested_node_assembler_tests.rs`).
A15. A call counts only when its handler returned: a non-zero Bash exit does, a failed, denied or malformed call does not
(`pipeline_returned_tests.rs`); an aborted call, and a result of images, get no reminder (`executor_nested_tests.rs`).
A16. The 30 s miss cache: a file created within 30 s of a miss is found after the TTL, per session
(`nested_node_assembler_tests.rs`).

## Known differences

1. **ApplyPatch.** Node triggers on the files an ApplyPatch call wrote. zcode-rs has no ApplyPatch tool, so there is
   nothing to trigger. If the tool is added, its written files take the same rule as Write.
2. **Result bytes.** Node measures `serialization.content`. Rust measures the text of the result it holds after its own
   result budget, so the fit check at the edge of a tool's budget can differ by the difference of the two texts. A result
   with an image, a document or a tool reference gets no reminder (Node appends a text block there).
3. **Parallel calls.** Node runs discovery of parallel calls concurrently, so which call gets a shared file depends on
   timing. Rust handles each call when its result arrives, in completion order. The set of delivered files is the same.
4. **Legacy encodings.** GB2312, GBK and GB18030 decode through `encoding_rs`, Node through iconv-lite. The round trip
   test is the same, and the two can differ for a few unmappable characters.
5. **Startup sources.** Node excludes the sources of the startup snapshot. Rust excludes the Project and User files of
   the session's current instruction snapshot (the one the model was told), which a `/cd` or a compaction reread can
   change. The two agree until then. A session that was never announced the files (a subagent with `injectAgentsMd:
false`) has an empty set, and no startup read is made for it.
6. **Relative Read keys.** As in Node, a relative `file_path` in history is keyed against the cwd at the time of the
   probe, so a `cd` after a relative Read can deliver a file once more.
7. **`/cd` and workspace roots.** One root per session, as Node. Additional directories do not own nested files.
8. **Persisted form.** Node stores the reminder in the tool result's model content too. Rust stores it in the
   committed `tool_result` and hides it in the cold projection (N11). The read-state restore already drops every
   `<system-reminder>` block from a stored Read result before it reads the numbered lines, so it ignores this one.
9. **Rewritten input.** Node discovers from the input the call ran with (`executionInput`, after a hook's
   `updatedInput`). The executor holds the scheduled input, so a PreToolUse hook that rewrites `file_path` or `path`
   changes what the tool read but not where discovery looks.
10. **Whole-file read.** The files port reads a file whole, where Node reads its first 16 KiB. The text is the same;
    a very large `AGENTS.md` costs a read of its full size.

11. **File grown after the stat.** Node decides the cut from its own stat, so a file that grows between the stat and the
    read is sent whole. Rust decides from `max(stat size, bytes read)` (and counts that in the notice), so the text is never longer
    than 16 KiB without its notice.
12. **Stop.** Node skips discovery on the call's abort signal. Rust drops a stalled discovery on Stop or shutdown; a
    steering submit lets it finish.
13. **Cold strip.** For a result of several blocks, or of none (an empty notebook renders to no block), the reminder is a
    block of its own, and the cold projection cannot tell it from an output that is only a reminder block. A single text
    result is cut only after its `\n\n` separator. An empty result loses its lone reminder block.

## Checked against Node, no difference

Also checked and equal to Node: discovery reads `kernel_api::history::active`, what the model sees, so the preserved
segment of a compaction boundary counts as Node's history does.

- Result `isError`: Node writes `isError = !success || isToolOutputError(...)` into the history entry (`runtime/helpers/
tool-result.ts`), and the probe skips such an entry. For Bash `isToolOutputError` is a provider-style failure or an
  interruption, which is what the Rust Bash `is_error` means (`output::is_error`), so the two agree on which results
  count. A returned call whose result is an error still gets a reminder (N2), and the next discovery does not count it.
- Context composition: Node classifies a history entry by its metadata source. The reminder is inside a tool result,
  which has no source, so it counts as `messages`. Rust measures the wire message, so it counts as `messages` too.
- Platform string: `EnvFacts.platform` is `darwin`, `win32` or `linux` (`env-local` `host::platform`, tested), the
  values Node's `process.platform` has, so the case folding of N3 and the history keys apply on a Mac.

## Verification

Tests first: the goldens and the spec, then the code. The tests are `crates/context/src/nested_node_golden_tests.rs`,
`nested_node_tests.rs` and `nested_node_assembler_tests.rs`; `crates/query/src/executor_nested_tests.rs`;
`crates/tools/src/pipeline_returned_tests.rs`; `crates/kernel-api/src/nested_instructions_tests.rs`;
`crates/base/src/text_encoding_tests.rs`; `crates/protocol-zcode/src/projection/nested_reminder_tests.rs`. Then
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace
--no-fail-fast` from `packages/rust-cli`. The desktop E2E is run by the user in the box, not here.
