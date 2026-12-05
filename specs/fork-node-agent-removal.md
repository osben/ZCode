# Removing the Node agent (fork)

Status: plan, decided 2026-11-28. Nothing removed yet. The S items and the first round of M items closed on 2026-11-28 (#652 to #663).

Goal: the desktop app runs only the Rust agent (`zcode-rs`, `packages/rust-cli`), and the Node agent runtime in
`apps/zcode-cli` is deleted. Node stays the reference until the gate below passes.

## Decision: the Node helper stays

The Node helper (`__zcode-rust-helper`, [fork-rust-node-helper.md](fork-rust-node-helper.md)) stays as a separate
small Node process after the agent is removed. It keeps the families Rust reaches only through it: plugin management
(F1), saved workflows and run history reads (F2), the Office runtime, helper-hosted MCP servers and MCP Apps (F3), the
`node_repl` host and the browser broker (F4), and the computer-use relay (F6). Porting those to Rust is out of scope.

Consequences:

- The helper bundle also keeps the jobs the Host runs from the Node bundle today: storage preparation and migrations
  (`storagePreparationEntry`, [fork-agent-runtime-selection.md](fork-agent-runtime-selection.md)) and seeding the
  official plugin cache (`bootstrap/src/app/bundled-plugins.ts`). Rust only reads that cache.
- "Delete Node" means: delete the Node agent runtime path and the code only it uses. The helper entry point and the
  packages it imports stay. The official plugin sources under `apps/zcode-cli/packages` stay until they have a home
  outside the agent.
- Plugin reload for the process root: done in #699 ([fork-rust-helper-plugins-live.md](fork-rust-helper-plugins-live.md)). The
  session-open re-read covers the process root, and a changed set installs a slot only when it differs from the baseline.
  A root session that opened before the change stays pinned to the process MCP group (no duplicate stdio children, the
  OAuth E2E concern). Not verified by a desktop E2E.
- A PluginHost plugin without a helper (TUI, `-p`) stays skipped. Low priority: the desktop always has the helper.

## Gaps to close before the switch

Sizes: S is under a day, M is a few days, L is a week or more. Sources are the parity spec and the feature specs.

| Item                                                                                                                                                                                                                     | Size |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---- |
| Done (#655): execution worktree section in the model context and the subagent `<env>` block                                                                                                                              | S    |
| Done (#654): ListModels tool                                                                                                                                                                                             | S    |
| Done (#659): hook input fields `traceId`, `turnId`, `riskLevel`, `sideEffectScope`, compact token counts ([fork-rust-hook-node-fields.md](fork-rust-hook-node-fields.md))                                                | M    |
| Done (#654): model retry env vars and Node's Retry-After rules                                                                                                                                                           | S    |
| Done (#652): CUA skill rules (`cuaPolicy`) for subagents                                                                                                                                                                 | S    |
| Done (#653): user fallback `~/.agents/mcp.json`, `MCP_TIMEOUT` on the settings lane, retired CUA MCP filter                                                                                                              | S    |
| Done (#657): `SendMessage` resume kept across a second rewind                                                                                                                                                            | M    |
| Done (#667 to #671, slice 6 gate): memory: extraction, `/dream`, index and the Host switch ([fork-rust-project-memory.md](fork-rust-project-memory.md))                                                                  | L    |
| Done: `communication` override and Node's Communication text ([spec](fork-rust-communication-prompt.md)), keys `cli-prefix`, `identity-intro`, `harness`, `context-management` ([spec](fork-rust-system-prompt-keys.md)) | M    |
| Not needed: microcompaction. Node has no config source for it ([fork-rust-microcompaction.md](fork-rust-microcompaction.md))                                                                                             | M    |
| Done (#658): topic resources, bot source guidance and group task permission scope. `ReplyToChannel` is off in Node too                                                                                                   | M    |
| Done (#662): imported history `sharedContext` and `removePreviousImportedSessionHistory`                                                                                                                                 | M    |
| Done (#661): off-peak layer B (lifecycle, control, `startNow`, guard, background agents, takeover, child binding)                                                                                                        | M    |
| Done (#681): off-peak layer B follow-ups: background shell commands in a run's work, notification turns on the run's ticket after the run's own turn, model announcement at a takeover                                   | M    |
| Done (#659, #663): `AutomationCreateLimitError` recovery and Host `toolSearchMode` (`auto` is local where Node picks native)                                                                                             | L    |
| Done (#660): compact summary replayed once without streaming after a failed stream                                                                                                                                       | S    |
| Done (#678): `session/debug` diagnostics for Developer Tools ([fork-rust-session-debug.md](fork-rust-session-debug.md))                                                                                                  | M    |
| Done (#677): reply language, the `# Language` reminder, `session/readReplyLanguage` and the title rule ([fork-rust-reply-language.md](fork-rust-reply-language.md))                                                      | L    |
| Done: no zcode-rs auto-memory on the desktop app-server, as in Node (user decision 2026-11-28)                                                                                                                           | S    |
| Done: LSP runtime in TUI and `-p` ([spec](fork-rust-lsp.md) "Plain CLI runs")                                                                                                                                            | M    |
| Done: official-auth plugins, image-search and zcode-site ([spec](fork-rust-official-auth-plugins.md))                                                                                                                    | M    |
| Done (#655): Desktop Context in the environment announcement (3.18 move)                                                                                                                                                 | S    |
| Done: nested AGENTS.md delivered as Node does (tool result reminder, triggers, 64 KiB budget, history dedupe, encodings) ([fork-rust-nested-agents-md.md](fork-rust-nested-agents-md.md))                                | M    |

Accepted, not closed: the cold Activity boundary uses the admission time of a queued input
([fork-rust-activity-summary.md](fork-rust-activity-summary.md)), and the differences listed under "Known
differences kept on purpose" in [fork-rust-agent-parity.md](fork-rust-agent-parity.md).

The enc:v1 credential format is not a blocker: Rust reads and writes it (`platform` `credentials.rs`). Only the
read-time migration of older values is not ported.

## Order

1. Close the S items, then the M items, then memory. The S items and the first M round are closed (#652 to #663, 2026-11-28).
2. Run the full desktop E2E gate on `ZCODE_E2E_AGENT_RUNTIME=rust` in the Linux box. A failure that also fails on Node
   is not a parity gap.
3. Flip the default runtime to `rust` and ship one fork release with Node still selectable.
4. Delete the Node agent runtime path, keeping the helper, storage preparation and the plugin cache seeder. Update
   AGENTS.md, the parity spec and the runtime selection spec in the same PR.

## Acceptance

- The E2E gate passes on Rust with no new skips.
- A fresh home on the Rust-only build has the official plugins, a migrated database and working helper families.
- No Host code path starts the Node agent.
