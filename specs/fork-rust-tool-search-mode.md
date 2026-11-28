# Rust agent: Host toolSearchMode

Status: implemented in zcode-rs (`packages/rust-cli`). Parity row: `specs/fork-rust-agent-parity.md`, "Tool search".

User decisions, 2026-11-28: port Node's behaviour exactly (modes `off`, `auto`, `local`; the model-facing name
`LocalToolSearch`; `DeferredToolCall`; the same notices and projection rules); `auto` on the coding-plan providers is
local, because Rust has no native tool search (work line F89 keeps every provider local).

## Node facts (checked against origin/fork 74a675cba)

- The Host setting `toolSearchMode` is `auto | local | off`, default `off` (`packages/shared/src/app-runtime-preferences.ts`,
  `DEFAULT_APP_TOOL_SEARCH_MODE`). `native` exists only as the CLI flag `--toolsearch-mode` (TUI and `-p`), never as a Host
  value.
- The agent reads it once per session runtime from `session/requestRuntimePreferences`
  (`resolveSessionStartupPreferences`, `zcode-protocol/server-operations.ts`). A fork or child
  (`source.kind === "inherit"`) copies `source.parent.toolSearchMode`. A Host answer of -32601 or -32020 gives `off`; any
  other failure blocks the runtime. A missing field is `off`.
- It lands in the runtime config as `toolSearch: { mode }` and does not change for that runtime.
- Node's app-server never reads `ENABLE_TOOL_SEARCH` (no hit in `apps/zcode-cli` outside tests). The env var is a Rust
  invention. Under the app-server the Host value is the only input.
- Per request, `resolveToolSearchMode(model, mode)` (core `tool/search/exposure.ts`): `off` stays `off`; `auto` is `native`
  when the model's `requestCapabilities.toolSearch` has `protocolSupported && defaultEnabled`, otherwise `local` when
  `model.properties.supportsToolCall`, otherwise `off`; `local` needs `supportsToolCall` (Node throws otherwise).
- `protocolSupported` is `apiType === "anthropic-messages"`. `defaultEnabled` is `protocolSupported` and the access is
  `zhipu-coding-plan-api-key`, or `zhipu-account` with mode `individual-coding-plan` or `team-coding-plan`
  (`adapters/src/model/tool-search.ts`).
- Local mode wire shape (`buildToolExposure`, `projectToolReferences`): the search tool is sent as `LocalToolSearch` with
  `LOCAL_TOOL_SEARCH_DESCRIPTION`; `DeferredToolCall` is sent in local mode only; a deferred tool is never in the tool list
  (a search reference does not load it), only a tool a compaction boundary promoted (`preCompactDiscoveredTools`) is
  resident; a search result's `tool_reference` blocks expand into one `<functions>` block of `<function>` lines plus a loaded
  or already-loaded reminder; stored `ToolSearch` names are rewritten to `LocalToolSearch` in the request copy only. Rules:
  [port-3.16.3-local-tool-search.md](port-3.16.3-local-tool-search.md).

## Owner and event order

One owner per session: `ToolSearchModes` (kernel-api `tool_search_mode`), the session's Host mode, fixed for that session
runtime. One writer: the Host reader of `session/requestRuntimePreferences`.

```text
Host                      protocol-zcode (HostPreferences)      kernel (ToolSearchModes)            query loop
 |                                                              | run starts                          |
 |                                                              | ensure(session root) ------------> | before the first step
 | <-- requestRuntimePreferences (one per root, 15 s cap) ----- |                                     |
 | answer {toolSearchMode, subagentRuntimeConfigEnabled} -----> | table[root] = mode (first answer    |
 |                                                              |  wins, a failure is not kept)       |
 |                                                              | mode(session) per request --------> | resolve(mode, model) -> off | local
 | fork / side chat ------------------------------------------> | inherit(parent, child): copy        |
 | session closes --------------------------------------------> | forget(session)                     |
```

- The reverse request is the existing one (`HostPreferences`, `protocol-zcode` `subagent_config.rs`). Its answer feeds the
  subagent gate and the tool-search mode, so there is one request per root session, not two.
- A request cannot run before the snapshot is set: `query::run` calls `ensure` before its first tool snapshot. A failed read
  fails the run (`the Host's toolSearchMode could not be read: ...`) and is asked again next run, as in Node, where any
  failure except -32601 and -32020 blocks the runtime. A fork or a side chat copies its parent's value in the protocol server
  (`Context::inherit_tool_search_mode`), so it does not ask. A child reads its root's value (the table resolves the subagent
  tree's root).
- A session with no entry is off. Cold open or reopen after a close asks again (the entry is forgotten on close).

### Consumers (all read the session's value, never the process `limits.request.tool_search`)

| Consumer                                                        | Where                                                                                        |
| --------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| tool snapshot and `find_for` (`ToolSearch`, `DeferredToolCall`) | `runtime` `search_gate.rs` (`SearchGated`), over the base registry                           |
| request builder, wire tools, history projection                 | `query` `request.rs` via `session_setting`, `deferred.rs` (`wire_tools`, `local_projection`) |
| dispatch of a `DeferredToolCall`                                | `query` `executor.rs`, `deferred_call.rs`                                                    |
| deferred listing and its notices                                | `context` `listings.rs` (`deferred_tools_for`, local when the request carries the wrapper)   |
| `/context` and the composition draft                            | `runtime` `usage` (`UsageAnalyzer::setting`, `wire`)                                         |
| post-compaction listing                                         | `context` `post_compact.rs` (same function)                                                  |

Without a table (TUI, `-p`) the process setting applies (`ENABLE_TOOL_SEARCH`, default on), now in Node's local shape.
Under the app-server `limits::tool_search` is always "on" (the tools exist) and the env var is ignored.

## Resolution

`HostToolSearchMode::setting(supports_tool_call)` (prompts `models.rs`) is the one place where Node's
`resolveToolSearchMode` lives in Rust: `off` is off; `auto` and `local` are local for a model with `supportsToolCall`, off
otherwise. Per provider, what Node's `auto` does and what Rust does:

| Rust provider (builtin config)                                               | api type           | Node `auto`         | Rust `auto` |
| ---------------------------------------------------------------------------- | ------------------ | ------------------- | ----------- |
| z.ai and bigmodel coding plan, API key (`zhipu-coding-plan-api-key`)         | anthropic-messages | native              | local       |
| z.ai and bigmodel account, individual and team coding plan (`zhipu-account`) | anthropic-messages | native              | local       |
| any `api-key` provider with `anthropic-messages`                             | anthropic-messages | local if tool calls | same        |
| any `api-key` provider with `openai-chat-completions` or `openai-responses`  | not anthropic      | local if tool calls | same        |
| ChatGPT account (`chatgpt-account`)                                          | openai-responses   | local if tool calls | same        |

## Product rules

1. Host `off` (the default, also an unsynced Host or -32601 / -32020): the request carries every tool inline, no
   `ToolSearch`, no `DeferredToolCall`.
2. Host `local`, and `auto` on a tool-calling model: the request carries `LocalToolSearch` (Node's local description and
   schema, `prompts/tools/LocalToolSearch.json`) and `DeferredToolCall` (`prompts/tools/DeferredToolCall.json`) when the
   session has a deferred tool; no deferred tool is in the list; there is no `defer_loading`, no placeholder tool, no beta.
   Both control tools are dropped when nothing is deferred. The local mode needs both controls (Node `controlsAvailable`):
   a toolset with `ToolSearch` but without `DeferredToolCall` runs with the mode off and every tool inline
   (`search_applies_in`).
   Subagent toolsets: the background allowlist has the pair, and so do Explore and general-purpose (disallow lists). A
   profile's own `tools` list is left as written, as Node's `resolveAllowedTools` does, so a plugin or custom agent with
   `[ToolSearch, Read]` has no wrapper and runs with tool search off.
3. A tool a compaction boundary carried over is resident (in the list, not deferred, no first-load reminder).
4. `LocalToolSearch` is an alias of `ToolSearch` (`LEGACY_TOOL_NAMES`): a deny rule, an allowlist or a hook matcher naming it
   means the search tool.
5. A `DeferredToolCall {name, input}` runs as its target (dispatch, permission check, hooks, metering, result) and the
   result is paired with the wrapper's call id. The assistant message in the history keeps the wrapper the model sent. It is
   refused with Node's texts when the request did not carry it (`DeferredToolCall is not available for this request.`), when
   the input is not exactly `{name: non-empty string, input: object}` (`Invalid DeferredToolCall input.`), when the target is
   not in the session's tools (`Tool not available in this request: <name>`), or when the target is resident or a control
   tool (`Call <name> directly using its normal tool call; DeferredToolCall only accepts deferred tools.`).
6. History projection (request copy only, the stored history is not touched): a call named `ToolSearch` or `LocalToolSearch`
   is sent as `LocalToolSearch`; a `tool_reference` expands to the tool's `<function>{"description","name","parameters"}</function>`
   line, a run of them in one `<functions>` block; a reference to a tool that is gone is dropped (all gone: `[Tool references
removed - tools no longer available]`); a successful search result adds the loaded reminder for tools first seen, or the
   already-loaded reminder for tools the model saw in an earlier assistant turn (results of one batch do not dedupe each
   other). There is no `Tool loaded.` note and no `Tool loaded: <name>` text in the local shape.
7. Notices: the deferred listing uses Node's local added-tools notice (`prompts/context/deferred_tools_local.txt`) and
   `LocalToolSearch` in the readded, removed and connecting-server paragraphs.
8. An off mode announces nothing: a request without the controls (the search tool and, in the local mode, the wrapper) gets no deferred listing, and the deferred listings a
   session wrote under local are not sent while the setting is off (the stored history keeps them). A session reopened with
   the Host mode now off therefore sees no "no longer available" notice for names it announced earlier.
9. `/context` and the composition draft read the Host's mode before they take the tool snapshot (Node `preview.ts`).
10. The unwrapped target goes through the same `execute` path as a direct call: permission rules, deny rules,
    PreToolUse and PermissionRequest hooks, metering. A deny rule on the target blocks it through the wrapper with the
    direct call's result (`runtime/tests/deferred_call_permissions.rs`).
11. A session's mode never changes while it runs; changing the Setting affects new and reopened sessions only; two sessions
    with different modes in one process do not affect each other.

Generated from Node: `crates/prompts/tests/golden/tool_search_local.json` holds the output of Node's real functions
(`LOCAL_TOOL_SEARCH_DESCRIPTION`, `renderToolSearchAnnouncement`, `localToolsLoadedReminder`, the `DeferredToolCall` contract
and the local definition renderer). The tests compare Rust against it byte for byte.

## Known differences

- `auto` on the coding-plan providers is local, where Node picks native. Reason: Rust has no native tool search; F89 keeps
  all providers local (user decision, 2026-11-28). The code point is `HostToolSearchMode::setting`.
- `local` on a model without tool calls is off in Rust; Node throws on the request.
- Announcements are rendered when they are written. Node re-renders them from their facts at projection time, so an
  announcement written under one mode and replayed under another (the Setting changed, then a cold reopen) keeps the old
  mode's text in Rust. The tool list and the reminders follow the current mode.
- Node's announcement also carries retraction, restored-name and needs-auth/failed MCP paragraphs; Rust's listing has its own
  connecting-server paragraph only (a gap that exists without this item).
- The UI and the stored records show a `DeferredToolCall` row as such; Node unwraps it before it is recorded and shows the
  target tool. The history keeps the model's own call, so replay needs no re-wrapping.
- A malformed `DeferredToolCall` input is refused with one text; Node returns the schema validator's text for a shape error.
- Node also counts connecting MCP servers as a reason to keep `LocalToolSearch` when nothing is deferred; Rust drops the
  control tools when nothing is deferred (its existing rule).
- A `tools` allowlist that names `DeferredToolCall` without `ToolSearch` keeps the wrapper in the list, but the mode is off
  for it, so the wrapper is not sent.
- `prompts/tools/ToolSearch.json` (the native description) is unchanged and used by the native shape that only a debug-build
  test declaration reaches.

## Acceptance (as tested)

- `kernel-api` `tool_search_mode_tests`: root sessions ask once; a failed read is not kept; a child reads its root's value; a
  fork keeps its parent's value after the Host changed; sessions are independent; a forgotten session asks again.
- `protocol-zcode` `subagent_config_tests`: one preferences request feeds both the gate and the mode; absent field is off;
  -32601 and -32020 are off; another error fails and is asked again; a value outside `auto | local | off` fails the reply.
- `query` `deferred_tests`, `run_tool_search_mode_tests`, `deferred_call_tests`: the wire shape per mode, the projection,
  the Host value winning over the process setting, `auto` per model capability, a failed read failing the run, the wrapper's
  unwrap and refusals.
- `context` `listings_local_tests`: the five announcement shapes in both modes against the goldens.
- `prompts` `tool_search_local_tests`: definitions, reminders and the two new tool definitions against the goldens.
- `cli` `limits_tests`: under the app-server the env var is ignored.
