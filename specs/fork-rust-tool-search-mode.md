# Rust agent: Host toolSearchMode

Status: design, not built. Stopped on 2026-11-28 at the point where `auto` needs a product decision (see "Blocker").

Decided by the user on 2026-11-28: port Node's behaviour exactly (modes `off`, `auto`, `local`; the model-facing name
`LocalToolSearch`; `DeferredToolCall`; the same notices and projection rules). Size L.

## Node facts (checked against origin/fork 74a675cba)

- The Host setting `toolSearchMode` is `auto | local | off`, default `off` (`packages/shared/src/app-runtime-preferences.ts`,
  `DEFAULT_APP_TOOL_SEARCH_MODE`). `native` exists only for the CLI flag `--toolsearch-mode` (TUI and `-p`), never as a
  Host value.
- The agent reads it once per session runtime from `session/requestRuntimePreferences`
  (`resolveSessionStartupPreferences`, `zcode-protocol/server-operations.ts`). A fork or child
  (`source.kind === "inherit"`) copies `source.parent.toolSearchMode`. A Host answer of -32601 or -32020 gives `off`; any
  other failure blocks the runtime. A missing field is `off`.
- It lands in the runtime config as `toolSearch: { mode }` and does not change for that runtime.
- Node's app-server does not read `ENABLE_TOOL_SEARCH` at all (no hit in `apps/zcode-cli` outside tests). The env var is
  a Rust invention. Under the app-server the Host value is the only input.
- Per request, `resolveToolSearchMode(model, mode)` (core `tool/search/exposure.ts`):
  - `off` stays `off`;
  - `auto` is `native` when the model's `requestCapabilities.toolSearch` has `protocolSupported && defaultEnabled`,
    otherwise `local` when `model.properties.supportsToolCall`, otherwise `off`;
  - `local` needs `supportsToolCall` (throws otherwise).
- `protocolSupported` is `apiType === "anthropic-messages"`. `defaultEnabled` is `protocolSupported` and the access is
  `zhipu-coding-plan-api-key`, or `zhipu-account` with mode `individual-coding-plan` or `team-coding-plan`
  (`adapters/src/model/tool-search.ts`).
- After resolution, `resolveToolSearchCatalog` turns the mode into `off` again when there is no deferred tool, no pending
  MCP server and no retained definition, or when the control tools are missing (`reason`: `provider_disabled`,
  `tool_unavailable`, `no_deferred_tools`).
- Local mode wire shape: the search tool is sent as `LocalToolSearch` with `LOCAL_TOOL_SEARCH_DESCRIPTION`;
  `DeferredToolCall` is sent only in local mode; deferred tools stay out of the tool list and are called through
  `DeferredToolCall {name, input}`; announcements are re-rendered from `metadata.toolSearchAnnouncement` at projection
  time; stored `ToolSearch` names are rewritten to `LocalToolSearch` in the request copy only. Full rules:
  [port-3.16.3-local-tool-search.md](port-3.16.3-local-tool-search.md).

## Rust today

- One process-wide `limits.request.tool_search` (`ToolSearchSetting`, from `ENABLE_TOOL_SEARCH`; unset is off under the
  app-server, on in TUI and `-p`). It feeds `ToolCatalog::new`, `step_tool_search` (query, usage, `/context`) and the MCP
  prewait.
- `step_tool_search` returns `Native` only for a capability `supports_tool_search == true`, which the product path never
  sets (a debug-only test declaration does). Everything else is the older local shape: the tool is called `ToolSearch`,
  loaded tools become plain definitions, history `tool_reference` blocks become the text `Tool loaded: <name>`.
- There is no `LocalToolSearch`, no `DeferredToolCall`, and no `toolSearchAnnouncement` metadata in Rust.
- `session/requestRuntimePreferences` is already asked once per root session (`protocol-zcode` `subagent_config.rs`,
  `HostSubagentConfig`), but only `subagentRuntimeConfigEnabled` is read from the answer.

## Gap against Node, by area

1. Mode source: Rust has no per-session mode. Needs the shared snapshot below.
2. Model-facing names: `LocalToolSearch` (alias of `ToolSearch` in the registry, `normalizeToolNameAlias`), and the new
   `DeferredToolCall` tool with Node's description, schema and handler.
3. Exposure: Node's `buildToolExposure` rules (deferred tools out of the list in local, `DeferredToolCall` only in local,
   the `enabled` rules above, control-tool availability).
4. Text: `LOCAL_TOOL_SEARCH_DESCRIPTION`, the local added-tools notice, the readded, removed, retraction and MCP status
   paragraphs, the loaded and already-loaded reminders. These must match Node byte for byte (golden from Node's
   `renderToolSearchAnnouncement` and `local-projection.ts`).
5. Projection: announcement attachments rendered at request time, search names rewritten per mode, `tool_reference`
   expansion for local (Node's form is a `<function>{...}</function>` definition block, not `Tool loaded: <name>`).
6. Consumers that must read the session value: the request builder, `ToolCatalog` and the deferred listing, the
   post-compaction listings (`context` `listings.rs`), `/context` and usage (`runtime/src/usage`), subagent requests.

## Owner and event order

One owner per session: the session's startup preferences snapshot, resolved before the first request and fixed for that
session runtime.

```text
Host                      protocol-zcode                     session actor / query
 | session/create|open ->   ask requestRuntimePreferences
 | <- reverse request --    (one per root session, 15 s cap)
 | answer {toolSearchMode} -> snapshot[session] = prefs -->   ContextRequest carries mode
 |                            fork/child: copy parent's        per request: resolve(mode, model)
 | session/close --------->  forget snapshot[session]          -> exposure (off | local | native)
```

- Reuse the existing reverse call. Do not add a second request. Turn `HostSubagentConfig` into a per-session
  preferences snapshot (`subagentRuntimeConfigEnabled`, `toolSearchMode`), one cache keyed by session id, filled on create
  and on cold open, copied to forks and children, forgotten on session close.
- A request can not run before the snapshot is set (same ordering as the subagent gate).
- -32601 and -32020 mean `off`; other failures block the session start, as in Node.
- The process `limits.request.tool_search` keeps serving TUI and `-p` only. Under the app-server the Host value wins and
  `ENABLE_TOOL_SEARCH` is ignored, because Node ignores it.

## Blocker: what `auto` resolves to

| Rust provider (builtin config)                                               | api type           | access                               | Node `auto`         |
| ---------------------------------------------------------------------------- | ------------------ | ------------------------------------ | ------------------- |
| z.ai and bigmodel coding plan, API key (`zhipu-coding-plan-api-key`)         | anthropic-messages | coding plan key                      | native              |
| z.ai and bigmodel account, individual and team coding plan (`zhipu-account`) | anthropic-messages | coding plan account                  | native              |
| any `api-key` provider with `anthropic-messages`                             | anthropic-messages | plain key (protocol yes, default no) | local if tool calls |
| any `api-key` provider with `openai-chat-completions` or `openai-responses`  | not anthropic      | plain key                            | local if tool calls |
| ChatGPT account (`chatgpt-account`)                                          | openai-responses   | account                              | local if tool calls |

Node would pick `native` for the coding-plan providers, which are the main providers of this product. The product path
of zcode-rs never goes native: `supports_tool_search` is always false (user decision, work line F89, all providers
local). Native in Node also has its own machinery (retained definitions, `delivery` records, stripped references,
`tool_reference` blocks, the `tool-search` beta header, `defer_loading` flags) that Rust has only in the older shape.

Building `auto` needs a product decision, so this item stopped before code:

- A: port Node's native mode too (L on top of this item), so `auto` on a coding plan behaves like Node.
- B: `auto` resolves to `local` in Rust wherever Node would say `native` (a recorded difference; the request shape on a
  coding plan then differs from Node's).

`off` and `local` (and `auto` on the non-coding-plan providers) are not blocked and can be built first as slices 1 to 4.

## Slices once the decision is made

1. Snapshot: per-session preferences cache in `protocol-zcode`, `toolSearchMode` parsed with the same default and error
   rules, fork and child copy, forget on close. Tests first (Host answers off, local, auto, missing, -32601, -32020, other
   error; fork copies; two sessions with different modes).
2. Mode resolution function (Node `resolveToolSearchMode` port) taking the session mode and the model capabilities, with
   the provider table above as its test.
3. `LocalToolSearch` and `DeferredToolCall` tools, the alias rule, Node's texts (goldens generated from Node's real
   functions).
4. Exposure and projection (announcement metadata, per-request rendering, name rewrite, definition blocks) and the
   consumers listed under "Gap" item 6.
5. Native shape for `auto` on coding plans, only if the decision is A.

## Acceptance

- Host `off`: the first request carries every tool inline (today's app-server behaviour).
- Host `local`: the request carries `LocalToolSearch` and `DeferredToolCall`, deferred tools are listed as Node lists them,
  the notices match Node byte for byte, a stored `ToolSearch` row is rewritten to `LocalToolSearch` in the request copy only.
- Host `auto`: per provider, the table above.
- A fork keeps its parent's mode; changing the setting affects only new sessions; two sessions with different modes in one
  process do not affect each other.
