# zcode-rs: plugins that need ZCode official auth (image-search, zcode-site)

Status: user decision 2026-11-29: option B (helper hosts, Rust relays) with the command endpoint in the helper (E1), in
one PR. Sections 1 to 11 are the phase 1 findings; section 12 records the decisions and section 13 what was built.
Applies to the desktop app-server (`spec.node_desktop`) with a Node helper. The TUI and `-p` have no Host to ask and
stay as they are: these plugins stay skipped there and no notice is added (Node has none).

Parent: `specs/fork-rust-node-helper.md` (F3, "OfficialAuth plugins stay skipped"), `specs/fork-node-agent-removal.md`
(row "Official-auth plugins"). The Node helper stays as a process; only the Node agent is being removed.

Rule for the whole feature: the identity headers (the JWT and the headers built from it) are never logged, never written
to disk, never put in an environment variable, never cached across requests. The one value that does reach a command's
env is the command endpoint's per-session bearer token, which opens only the allowed `/api/v1/sites` routes and never
holds the JWT. Tests use fake values only.

## 1. Problem

Two official plugins declare an MCP server with `auth: {type: "zcode_official", provider: "jwt_token"}`:

| Plugin         | Server         | Transport | Notes                                                                                                                                                                                                               |
| -------------- | -------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `image-search` | `image_search` | http      | `url: ${ZCODE_BASE_URL}/api/v1/mcp/server/image_search`, `timeoutMs: 90000` (`image-search-plugin/.zcode-plugin/plugin.json:15-22`)                                                                                 |
| `zcode-site`   | `sites`        | stdio     | `node ${ZCODE_PLUGIN_ROOT}/dist/server.mjs`, has `ui.surfaces` (a panel), eight slash commands, a `site-deploy` skill whose script calls the command endpoint (`zcode-site-plugin/.zcode-plugin/plugin.json:18-24`) |

Under Node both work. Under zcode-rs both are skipped even with the helper: `select.rs` `node_dependency` returns
`OfficialAuth` for any server with an `auth` key (`crates/ext/src/plugins/select.rs:205-231`), and `admit` only serves
`PluginHost` and `NodeRepl` dependencies (`select.rs:296-316`). The helper would not work for them anyway today, see 3.2.

## 2. Node facts

### 2.1 How a server is marked official-auth

- `.mcp.json` / `plugin.json` key `auth` must be exactly `{type: "zcode_official", provider: "jwt_token"}`; any other
  shape throws and the server is disabled, never falls back to anonymous
  (`adapters/src/plugins/mcp-official-auth.ts:19-36`).
- Allowed on `http` and `stdio`, rejected on `sse`; rejected together with `oauth`
  (`adapters/src/plugins/mcp.ts:202-212, 219-223, 265-272`).
- The host stamps provenance `{mcpKey, pluginId, source: "plugin"}` and overrides any `official` field the plugin
  declared (`mcp-official-auth.ts:42-47`, `mcp.ts:249-253, 287-289`).
- Static `headers` on an http official server must not contain a reserved header (Authorization,
  X-Bigmodel-Authorization, Bigmodel-Target-Type, Bigmodel-Organization, Bigmodel-Project, X-Coding-Plan-Api-Key,
  mcp-session-id, mcp-protocol-version) (`mcp.ts:273-282`; `shared/src/official-mcp-auth.ts:19-25, 48-53`).
- A plugin counts as official (builtin source, may use workspace/session isolation) when its marketplace is the ZCode
  official one (`mcp.ts:183-199`). Trust for credentials is decided by the target origin, not by the plugin
  (`shared/src/official-mcp-auth.ts:179-229`: https origin equal to the current ZCode API origin, no userinfo; dev
  switch `ZCODE_OFFICIAL_MCP_DEV_TRUSTED_ORIGINS` allows listed http loopback origins only).

### 2.2 Who fetches the token

The agent never holds a credential. It asks the Host with a reverse request, once per outbound request.

- Method: `interaction/requestOfficialMcpAuthHeaders` (`shared/src/zcode-protocol/index.ts:4770`).
- Params (strict): `{requestId, workspace: {workspacePath, workspaceIdentity?, workspaceKey}, pluginId, consumer?:
"mcp-server" | "plugin-command", mcpKey?, targetOrigin}`. `mcpKey` is required for `mcp-server` and forbidden for
  `plugin-command` (`index.ts:3130-3160`). No secret in the request.
- Result: `{ok: true, headers: Record<string,string>}` or `{ok: false, reason}` with reason one of
  `official_auth_unavailable`, `official_auth_plan_required`, `official_mcp_origin_untrusted` (`index.ts:3168-3190`).
- Agent side port: `createOfficialMcpAuthHeadersPort` (`bootstrap/src/zcode-protocol/official-mcp-auth-port.ts:48-89`).
  Every failure (no context yet, no workspace, transport error) becomes `official_auth_unavailable`, error text is
  dropped. `workspaceKey = workspaceKey || workspaceIdentity || path`. The pool is built before the protocol server, so the
  context is a lazy holder (`zcode-protocol-entrypoint.ts:264-316`).
- Host handler: `packages/services/src/zcode-agent/zcodeAgentService.ts:3411-3534`.
  1. Params parse (`-32602` on failure).
  2. Workspace routing: the workspace must be one this CLI client owns (`routeClientMessage`, or for the `mcp-status`
     lane `clientWorkspaces.get(client)?.get(resolveWorkspaceKey(...))`, and only for `consumer == mcp-server`);
     otherwise `-32602 "Request workspace is not owned by this CLI"` (`zcodeAgentService.ts:3094-3134`).
  3. Origin second check **before** any credential is read: `officialMcpTrustedOrigins.isTrusted`, error in the check
     means untrusted. On a miss the answer is `official_mcp_origin_untrusted` and a warn log with ids only.
  4. `officialMcpAuthHeadersResolver.resolveHeaders` (`packages/services/src/official-mcp/officialMcpCredentials.ts:
450-495`): no time-based cache, only coalescing of concurrent calls (per mode: plan-required for MCP, plan-optional
     for commands). Credential is the MaaS login JWT in `X-Bigmodel-Authorization` (plus `Authorization`, optional
     `Bigmodel-Target-Type`, and `Bigmodel-Organization` + `Bigmodel-Project` as a pair or not at all).
     The JWT has no refresh flow (`officialMcpCredentials.ts:37-56`): an expired token shows up as a server 401/403.
  5. Logging: first issuance per (plugin, mcpKey, workspace) at info, later at debug, header names and target type only
     (`summarizeOfficialMcpIdentityHeaders`, `shared/src/official-mcp-auth.ts:153-170`).
- Wiring in the Host: `packages/services/src/node.ts:2659-2680` (`officialMcpAuthHeadersResolver`,
  `officialMcpTrustedOrigins` with `resolveCurrentZCodeEndpointOrigin`, which includes the Settings override).

### 2.3 How the token reaches the server

http (image_search): per request, inside the transport fetch.

- `createOfficialMcpAuthFetch` wraps the proxy/CA aware fetch (`adapters/src/mcp/official-auth.ts:107-361`). It is the
  only egress for the credential.
- Every request, not only the first: check the URL origin against the configured endpoint (`:129-134`), check the
  trust registry (`:135-150`, fail closed with zero network requests), ask the Host (`:169-209`), `set`-merge the
  headers over anything the SDK or static config put there (`:436-460`), strip `x-request-id`/`x-trace-id` (`:229-230`),
  `redirect: "manual"` (`:243-248`).
- Auth unavailable: the request still goes out anonymously so the server answers with its structured error
  (`:187-209`, test OMCP-CALL-002). `authApplied` is false then.
- One retry after a 401 only if headers were applied (`:319-332`); then 401 -> `official_auth_rejected`, 403 ->
  `official_auth_forbidden`, 3xx -> `official_auth_redirect_blocked` (`:334-356`). The failure kind is reported by a hook
  at the throw site because the SDK wraps the error (`:48-59`).
- Non-tools/call responses are classified (429, 5xx, body codes 3001, 1000, JSON-RPC 1006, 3101)
  (`:363-398`). A server request id from the response header is attached to the matching tool result.
- Tool descriptors of an official http server carry `official: true`, which makes the tool error ids trusted
  (`adapters/src/mcp/descriptor.ts:37-39`, call site `adapters/src/mcp/index.ts:812-816`).

stdio (zcode-site): per outbound MCP message, in `params._meta`.

- Key `com.zcode/official-mcp-auth` (cross-language constant, `shared/src/official-mcp-auth.ts:34`). Value
  `{ok: true, headers}` or `{ok: false, reason}` (`adapters/src/mcp/index.ts:192-202`).
- `requestMetaProvider` is attached only when the config has `auth` and host-made provenance
  (`adapters/src/mcp/index.ts:2365-2381`) and runs on every outbound message
  (`adapters/src/mcp/stdio-transport.ts:85`). `resolveOfficialStdioAuthMeta` (`index.ts:1389-1470`) resolves the origin
  from the host (`resolveZCodeApiOrigin`, there is no URL in stdio), checks trust, asks the Host, and on any failure sends
  `{ok: false, reason}` instead of failing the connection. Without a port, trust registry or origin resolver it sends
  `official_auth_unavailable`.
- The key never appears for a server without official provenance (test OMCP-S06).
- The plugin process reads the headers from the message and calls zcode-server itself; zcode-site does it per request,
  does not cache, does not retry a 401 (`zcode-site-plugin/src/server/api.ts:12-60`). A missing or malformed key is
  treated as unavailable, never anonymous.

### 2.4 Refresh, expiry, sign-out

- No agent-side cache. Each request asks again, so a login, a logout, a plan change or a team switch is picked up on
  the next request without a reconnect (test "re-resolves credentials after login without reconnecting").
- Host coalesces concurrent asks; each settled result is dropped at once.
- No token refresh exists. An expired JWT is a server 401, retried once for http, then `official_auth_rejected`.
- Signed out: Host answers `official_auth_unavailable`. http sends the call anonymously and the server returns the
  structured error; stdio sends `{ok:false, reason}` and the plugin reports the reason. Connection and tool discovery
  are not affected (`zcode-protocol-entrypoint.ts:264-266` comment). Settings shows `not_authenticated`.
- No plan: MCP gets `official_auth_plan_required` (identity header only is sent for http, test OMCP-CALL-003). The
  command consumer is plan-optional and gets the login identity.

### 2.5 The official command endpoint

For slash commands and the `site-deploy` skill, which run as Bash children and must not hold a credential
(`bootstrap/src/official-command-endpoint/CONTRACT.md`).

- One local HTTP server per agent process: UDS in a private temp dir on POSIX, random named pipe on Windows
  (`endpoint.ts:63-82`). One random 32 byte token per session, in the env of that session's Bash and tool children:
  `ZCODE_OFFICIAL_ENDPOINT`, `ZCODE_OFFICIAL_ENDPOINT_TOKEN` (`endpoint.ts:290-310`, `shared/src/runtimeEnv.ts:20-21`).
  The env is added through a wrapper of the execution port, foreground and background runs alike, and not for
  `base: "empty"` requests (`endpoint.ts` `withOfficialCommandEnv`).
- Allowed routes are listed in `official-command-endpoint/contract.ts` (`OFFICIAL_COMMAND_ROUTES`): only
  `/api/v1/sites` today, owned by plugin `zcode-site`. Anything else is 403.
- Per request: find the session by token, take that session's workspace (a shared CLI's cwd is not a workspace, the
  Host once rejected it), ask the Host with `consumer: "plugin-command"` and no `mcpKey`
  (`official-mcp-auth-port.ts:99-147`), replace all client credentials with the headers, add `X-ZCode-App-Version`,
  `redirect: "manual"`, stream the response back through the proxy/CA aware fetch (`endpoint.ts:110-240`).
- No identity: 401 with header `X-ZCode-Official-Endpoint-Error: unauthenticated`. Other identity failures: 502 with a
  2007 body. Unreachable server: 502 `network`.
- `POST /api/v1/sites/{id}/deployments` is reported to a per-session observer before auth, for the `site_deploy`
  feature header.
- Consumers: `skills/site-deploy/scripts/zcode-site.mjs:45-46` and the commands in `zcode-site-plugin/commands/`.
- Under Rust the env vars never exist today, so these commands would report signed-out even if the MCP side worked.

### 2.6 Remote workspaces

- The request carries `workspace.workspaceIdentity` and the key `workspaceIdentity?.trim() || workspacePath`.
  The Host routes by key against the workspaces this CLI client owns, never by path alone.
- The Node agent has no source for `workspaceIdentity` at the pool level (only `ZCODE_WORKSPACE_IDENTITY` env), a known
  gap documented in `official-mcp-auth-port.ts:34-47`. The key still comes from the session when the protocol entry
  gives one (managed worktree fix, `docs/git/worktree.md` 9.3).
- A plugin MCP server of a remote workspace is not forced to run remote. For helper-hosted servers (F3) the server and
  its credential headers stay on the Host machine ("always on the main env").

### 2.7 What tests pin (Node)

`adapters/tests/mcp-official-auth.test.ts` (per-request injection, set-merge, untrusted origin = zero requests, anonymous
send, 401 retry once, no 403 retry, redirect blocked, request id, rotation, abort signal, correlation header strip),
`mcp-official-auth-stdio-meta.test.ts` (OMCP-S01..S06, CR-02 resolver errors), `mcp-official-auth-integration.test.ts`
(no OAuth, fail closed on 401, diagnostics, re-resolve after login), `plugin-official-mcp-auth.test.ts` (OMCP-001..002,
S07..S09, reserved headers), `bootstrap/tests/official-mcp-auth-port.test.ts` (workspace identity, worktree key,
unready context, transport failure), `official-command-endpoint/endpoint.test.ts` (per-session token, routes, stream,
401 vs 2007, observer, env wrapper keeps background lifecycle).

## 3. Rust today

### 3.1 Plugin admission

`select.rs` skips both plugins as `SkipReason::NodeRuntime(NodeDependency::OfficialAuth)`. A plugin-host plugin with an
official server is also kept out (`needs_official_auth`, `select.rs:332-340`). The skip is logged at info
(`select.rs` `log`). Tests: `select_tests.rs:467, 472-497`.

### 3.2 Helper-hosted servers do not carry auth either

Rust marks a helper-hosted server `McpTransportConfig::NodeHelper` and sends only the name; the helper takes the config
from its own Node plugin resolution (`specs/fork-rust-node-helper.md` F3, "One source of server configuration"). The
model's tool calls and panels both go to the helper's Node MCP pool, and a tools/call is a Node adapter call
(`bootstrap/src/fork-rust-helper/mcp-host.ts:197-232, 279-330`), so Node's whole official path would run, with these gaps:

- The helper's pool is created with no `officialMcpAuth` (`fork-rust-helper/runtime.ts:105-129`). With no trust registry
  an http official server throws `official_auth_unavailable` on every request (`adapters/src/mcp/index.ts:2441-2447`),
  and a stdio one sends `{ok:false, reason: official_auth_unavailable}` (`index.ts:1424-1426`).
- The helper's `requestClient` refuses everything except the two browser methods (`runtime.ts:148-160`), so even a port
  would have no Host to ask.
- Rust relays only `helper/authorizeAppTool`, `helper/sampleModel`, `helper/elicitation`, `interaction/browserList`,
  `interaction/browserExecute` (`protocol-zcode/src/fork/node_helper_requests.rs:20-27`,
  `helper_answers.rs:170-210`).

### 3.3 Reverse requests to the Host

`ask_host(context, limit, method, params)` (`protocol-zcode/src/subagent_config.rs:42-70`) is the one channel for Host
reads (`session/readReplyLanguage`, `session/requestRuntimePreferences`): it waits for the attach acknowledgement and
the answer under one bound, and maps timeout and JSON-RPC errors. `interaction/requestCredentialCipher` and
`interaction/requestProviderRuntimeHeaders` use `peer.request` directly (`cipher.rs`, `headers.rs`). The helper path
already relays Host requests with an ownership check of the session (`relay_browser`, `helper_answers.rs:186-210`).

### 3.4 Rust-hosted http and stdio

`McpTransportConfig::Http {url, headers}` and `Stdio {...}` have no hook to add per-request headers or per-message
`_meta` (`env-local/src/mcp/mod.rs:120-165`, `http.rs`, `stdio.rs`). A Rust-hosted stdio server can run on a remote
machine (`MachineName`), so a `_meta` injection there would hand a token to a remote process.

## 4. Options

All options keep the Host as the only identity authority and keep the Host-side origin check. They differ in who runs the
server and who makes the reverse request.

### Option A: Rust hosts the server and injects the token itself

Owner of the token in transit: the Rust agent, in memory, per request.

Order: model call -> Rust MCP client -> Rust transport wrapper `ask_host(requestOfficialMcpAuthHeaders)` -> Host
(trust check, resolve) -> headers back -> wrapper sets headers (http) or `_meta` (stdio) -> server.

Changes:

- Rust: a header-resolving wrapper in `env-local` http transport (origin check, trust check, per-request ask, set-merge,
  strip, manual redirect, one 401 retry, classification, request id), a `_meta` stamp on every outbound stdio message,
  an `official` flag on tool descriptors, parsing of `auth` in `ext` config, `plugins/select.rs` stops skipping.
- Helper: none. Host: none.

Problems:

- zcode-site declares `ui.surfaces`, so by the F3 rule it must be helper-hosted (panel and model need one instance, and
  only Node's `mcp-ui` speaks the panel protocol). A Rust-hosted `sites` server would have no panel. So A can serve
  image-search only, and the stdio half would still need B.
- A second implementation of about 600 lines of Node behavior (`official-auth.ts`, classification, 401 rules) that must
  stay byte-compatible with the Node tests and drift with the Host contract.
- Remote machines: a stdio official server on a remote machine would receive the token. Needs an explicit refusal.

### Option B: the helper hosts the server, the helper asks the Host through Rust (recommended)

Owner of the token in transit: the helper process (memory, per request), via a Rust relay. The Host stays the owner of
the credential.

Order for http (image_search):

```mermaid
sequenceDiagram
  participant M as Model turn (Rust)
  participant R as Rust agent
  participant H as Node helper
  participant D as Desktop Host
  participant S as zcode-server
  M->>R: tools/call image_search
  R->>H: helper/mcp/send tools/call
  H->>H: Node adapter: origin + trust check
  H->>R: interaction/requestOfficialMcpAuthHeaders (workspace, pluginId, mcpKey, targetOrigin)
  R->>R: workspace owned by this agent? params valid?
  R->>D: interaction/requestOfficialMcpAuthHeaders (same params)
  D->>D: route by workspace key, origin second check, resolve
  D-->>R: {ok:true, headers} or {ok:false, reason}
  R-->>H: same result
  H->>S: POST with headers (proxy/CA aware, manual redirect)
  S-->>H: response (401 once: ask again)
  H-->>R: helper/mcp/message result
  R-->>M: tool result
```

Order for stdio (sites): the same relay, triggered by `requestMetaProvider` before every outbound message of the helper's
Node stdio transport; the plugin process calls zcode-server itself. Panel calls go through the helper's existing
`mcp/ui*` paths and get the same `_meta`, because the transport stamps every message.

Changes:

- Helper (Node, `bootstrap/src/fork-rust-helper/runtime.ts`): pass `officialMcpAuth` to `createMcpAdapterConnectionPool`
  with `authHeadersPort` (`createOfficialMcpAuthHeadersPort` over a lazy context), `resolveZCodeApiOrigin`
  (`resolveRuntimeZCodeEndpointOrigin(env)`, same expression as the trust registry), `trustedOrigins`
  (`createOfficialMcpTrustedOriginRegistry`, dev env allowed as in the entrypoint) and `workspaceIdentity` from
  `ZCODE_WORKSPACE_IDENTITY` when set. Extend the helper `requestClient` whitelist with
  `interaction/requestOfficialMcpAuthHeaders`, forwarded to Rust like the browser methods. Result is parsed with
  `zcodeOfficialMcpAuthHeadersResponseSchema`.
- Rust `protocol-zcode`: a new helper request `interaction/requestOfficialMcpAuthHeaders` in `node_helper_requests.rs`
  and `helper_answers.rs`. It checks the params against the shared schema, checks that `workspace` is one this agent owns,
  forwards to the Host with one bound (same as `ask_host`) and returns the Host's answer unchanged. Any failure becomes
  `{ok:false, reason: "official_auth_unavailable"}`, never an RPC error that could be read as anonymous success.
  The headers value is a secret type that prints nothing; the relay logs ids and result kind only.
- Rust `ext/plugins/select.rs`: with a helper, an `OfficialAuth` plugin is helper-hosted (all its servers
  `NodeHelper`, `MachineName::primary()`), so skills, commands, panel and tools load. Without a helper the skip stays.
  The `needs_official_auth` early return and the `served` rule change; the two skip tests flip.
- Host: no change.

Risks:

- Headers cross two pipes (helper-Rust, Rust-Host). Both are local stdio. They are in memory only and in no log.
- Extra latency per request (one more hop). Node's own agent already pays one hop; the helper adds one. Measured in the
  acceptance cases.
- Workspace key must be the one the Host knows. The helper gets `workspace` from `helper/mcp/connect` and
  `helper/session/open`, taken from the Rust session, so the key is the same the Rust agent registered with the Host.

### Option C: the helper asks the Host directly

Owner: the helper talks to the Host itself.

Needs a new channel from Electron Main to a child of the Rust agent (socket or inherited pipe) and a second attached
client for the Host to route by. The Host routes a request only to a workspace "owned by this CLI client"
(`zcodeAgentService.ts:3094-3134`); the helper would own none. That would need a new owner model in `zcodeAgentService`
and in Main, which AGENTS.md rules out ("Main does not hold ... business state", one Local Host per window, no extra
agent attachments). It also removes Rust's ownership check on the workspace. Not recommended.

### Option D: Rust fetches headers and passes them to the helper at connect time

Owner: Rust, with a copy in the helper. Fails the rules: it is a cache (headers are per request and can change after
login, logout or plan switch), the helper keeps a credential for the lifetime of a connection, and a long-lived stdio
server would send stale headers. Rejected.

### Comparison

| Aspect                     | A Rust hosts       | B helper hosts, Rust relays             | C helper direct    |
| -------------------------- | ------------------ | --------------------------------------- | ------------------ |
| zcode-site panel works     | no (needs helper)  | yes                                     | yes                |
| New code                   | Rust, large        | Rust relay (small), Node wiring (small) | Host + Main, large |
| Reuses Node tests/behavior | no, reimplements   | yes, same adapter                       | yes                |
| Host change                | none               | none                                    | yes                |
| Ownership check at Rust    | n/a                | yes                                     | no                 |
| Token on remote machine    | possible for stdio | no, helper is local                     | no                 |
| Matches "helper stays"     | partly             | yes                                     | yes                |

## 5. The command endpoint (second decision)

The MCP half works with B. The slash commands and `site-deploy` need `ZCODE_OFFICIAL_ENDPOINT` in the Bash env of the
session. Two placements, both keep Node as the code that talks to zcode-server through the user's proxy and CA:

- E1 (recommended): the helper hosts the existing `createOfficialCommandEndpoint`. Its `resolveHeaders` is the same
  helper-to-Rust-to-Host relay with `consumer: "plugin-command"`. Rust asks the helper once per session for the env
  pair (`helper/officialEndpoint/env {sessionId, workspace}`), caches the pair per session, and adds it to the Bash and
  background tool env overlay except for clean-env requests. The helper starts lazily; if there is no helper, the env is
  absent and commands report signed-out, as Node does when the endpoint is unavailable. Closing a Rust session tells the
  helper to forget the token.
- E2: Rust hosts a native endpoint (UDS server, route allowlist, streaming proxy through `net` egress). More code, a
  second copy of the route table, no gain in a credential boundary.

The relay for `plugin-command` must also apply the ownership check, and the route allowlist stays in the helper's
endpoint (`OFFICIAL_COMMAND_ROUTES`), unchanged.

If the user prefers to ship the MCP half first, E1 is a separate slice (see 9); the plugin then loads with working tools
and panel but the commands print the signed-out message. This is a visible gap and is listed as a decision below.

## 6. Product rules

1. With a helper on the desktop app-server, `image-search` and `zcode-site` load under zcode-rs and behave as under
   Node: tools, skills, commands, panel.
2. Without a helper (TUI, `-p`, helper command missing) they stay skipped, logged at info as today.
3. The Host is the only identity authority. The Host-side origin check and workspace routing run on every request.
4. Headers are fetched per request, never cached, never persisted, never in env, never in a log line, never in an error
   message or a tool result. Logs carry header names, target type, ids, durations, result kind.
5. A relay failure of any kind (no Host, timeout, bad params, workspace not owned, Host error) is
   `official_auth_unavailable`. It is never an anonymous success for stdio; http keeps Node's rule of sending the call
   without identity so the server answers with its structured error.
6. The helper process, never a remote machine, runs official servers. A plugin that declares an official server is always
   helper-hosted on the primary machine.
7. The relay forwards only `interaction/requestOfficialMcpAuthHeaders` with the shared strict schema. No other Host
   method becomes reachable through the helper.
8. Sign-out, login, plan change and team switch take effect on the next request, without a reconnect.

## 7. Risks and handling

| Risk                                        | Handling                                                                                                                                                                                       |
| ------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Credential in a log                         | Secret wrapper in Rust, header names only in logs (shared `summarizeOfficialMcpIdentityHeaders` in Node); a test that scans captured logs of the relay and the helper for the fake token       |
| Credential in a panic, `Debug`, error text  | No `Debug` of the result; errors carry enum reasons only                                                                                                                                       |
| Cache lifetime                              | None. Relay coalescing is not added; the Host already coalesces                                                                                                                                |
| Refresh race on login/logout                | Each request asks again; a request in flight at logout may still use the old headers once, as in Node                                                                                          |
| 401 retry loop                              | Node's one retry stays in the helper's adapter; the relay adds none                                                                                                                            |
| Slow Host blocks tool calls                 | Bound on the relay; timeout maps to unavailable; the helper passes the abort signal so a cancelled call drops the ask                                                                          |
| Workspace of another agent                  | Ownership check in Rust before forwarding; Host re-checks by routing                                                                                                                           |
| Origin drift (Settings override vs env)     | The Host check uses Settings override; the helper trust check uses env. They must give the same origin. See open question 3                                                                    |
| Plugin could read headers of another plugin | Not new: any official plugin may request identity (trust is by origin, documented in `shared/src/official-mcp-auth.ts:191-198`). A stdio official plugin holds credentials and is trusted code |
| Helper crash mid-request                    | Existing helper restart rules; the call fails, the next one asks again                                                                                                                         |
| Panel and model use different instances     | Not possible: both go to the same helper pool entry (F3)                                                                                                                                       |
| `tools/call` request id correlation         | Stays in the Node adapter (span based); the pipe uses the adapter's `callTool`, so it is kept                                                                                                  |

## 8. Process changes (option B plus E1)

| Process                 | Change                                                                                                                     |
| ----------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Node helper             | `officialMcpAuth` in the pool; Host client whitelist grows by one method; helper endpoint hosting (E1); no credential kept |
| Rust `ext`              | `select.rs`: OfficialAuth plugins are helper-hosted when a helper exists; skip tests updated                               |
| Rust `protocol-zcode`   | helper request relay with ownership check; `helper/officialEndpoint/env`; env overlay for Bash/background tools            |
| Rust `cli` assemble     | pass the endpoint env into the tool env overlay; closing a session releases its token                                      |
| Desktop Host (services) | none                                                                                                                       |
| Shared protocol         | none for the Host method; a new helper-internal method name for E1 is added to the helper protocol constants               |

## 9. Slices (for phase 2)

1. Spec, fake-token test seam, helper wiring plus relay for MCP (image-search works, with a fake Host in tests).
2. `select.rs` admission, zcode-site MCP and panel (stdio `_meta`).
3. Command endpoint (E1): helper hosting, env overlay, session release.
4. Desktop E2E pass and docs cleanup (`fork-rust-node-helper.md` line about OfficialAuth, removal plan row).

## 10. Acceptance cases

Rust unit and integration tests, fake token strings only:

- AO-01: with a helper, `image-search` and `zcode-site` are loaded, all servers `NodeHelper` on the primary machine;
  without a helper both are skipped as `OfficialAuth` (flips the two cases in `select_tests.rs`).
- AO-02: a plugin-host plugin with an official server is admitted with a helper.
- AO-03: the relay forwards `interaction/requestOfficialMcpAuthHeaders` params unchanged and returns the Host's answer
  unchanged for ok, `official_auth_unavailable`, `official_auth_plan_required`, `official_mcp_origin_untrusted`.
- AO-04: relay refuses a workspace this agent does not own (`ok:false, official_auth_unavailable`, Host not called).
- AO-05: relay maps timeout, Host error, no attach and malformed params to `official_auth_unavailable`, with no text of
  the failure in the answer.
- AO-06: only this one method is relayed; another `interaction/*` from the helper is refused.
- AO-07: no log line, error, tool result or debug output of the relay contains the fake token or a header value
  (captured-log scan).

Helper (Node tests, same style as `official-mcp-auth*.test.ts`):

- AO-10: http official server through the helper: each request (initialize, tools/list, tools/call) carries the identity
  headers; headers change between two calls when the fake Host rotates them.
- AO-11: untrusted origin: zero network requests, kind `official_mcp_origin_untrusted`.
- AO-12: 401 once then success; persistent 401 is `official_auth_rejected`; 403 and 3xx are classified; no retry on 403.
- AO-13: signed out (`official_auth_unavailable`): http sends the call without identity and surfaces the server's
  structured error; stdio plugin receives `{ok:false, reason}` and no network call.
- AO-14: stdio: every outbound message, including the panel's calls, carries `com.zcode/official-mcp-auth`; a server
  without official provenance never does.
- AO-15: helper `requestClient` refuses every other Host method.

Desktop behavior (E2E, section 11):

- AO-20: signed in, a turn calls the image search tool and gets a result; the zcode-server fixture saw an identity header.
- AO-21: sign out, call again: the structured not-authenticated error, no crash, plugin stays loaded.
- AO-22: sign in again, call again: works with no reconnect.
- AO-23: the Sites panel opens and lists data; delete and rename go through the same server.
- AO-24: `/site-status` (a slash command) reaches the endpoint, gets the identity, and the response is streamed back; a
  token from another session is refused with 403.
- AO-25: settings MCP list shows the official servers connected when signed in and `not_authenticated` when signed out.
- AO-26: an expired JWT (fixture answers 401) ends as `official_auth_rejected` after one retry.

Desktop E2E results (box runner, Linux arm64, 2026-11-30; each spec ran on both agents):

| Spec (`packages/desktop/test/e2e/plugins/official-auth/`) | Covers                     | rust | node |
| --------------------------------------------------------- | -------------------------- | ---- | ---- |
| `official-auth-image-search.test.ts`                      | AO-20, AO-21, AO-22, AO-26 | pass | pass |
| `official-auth-sites-command.test.ts`                     | AO-24 (endpoint)           | pass | pass |
| `official-auth-sites-panel.test.ts`                       | AO-23 (panel lists data)   | pass | pass |

Not covered by an E2E yet: AO-25 (settings row states), delete and rename from the panel, a `/site-status` typed
through the composer (the probe is a Bash call from a model turn, see 11.1).

## 11. Desktop E2E that exist

Before this change the only official-auth coverage was `settings/mcp/manual-review/pending/mcp-official-auth-routing.test.ts`
(`OMCP-SETTINGS-01`, `-04`, inline plugin `e2e-official-auth`, Node CLI `mcp-status` lane). It does not cover Rust or the
helper: a plugin outside the `zcode-plugins-official` marketplace is not helper-hosted (13.4).

New specs (2026-11-30) in `packages/desktop/test/e2e/plugins/official-auth/`, all run under both agents:

- They use the real `image-search` and `zcode-site` plugins from the seeded official plugin cache (default-enabled), not
  an inline copy, so the Rust marketplace gate (`select.rs` `node_dependency`) is the one that ships.
- `helpers/official-auth-plugins-fixture.ts` (hooked in `wdio.conf.ts`, keyed by spec name) starts a fake zcode-server
  and makes it the `ZCODE_BASE_URL` origin (plus `ZCODE_ENDPOINT_ORIGIN`, `ZAI_BUSINESS_BASE_URL` and
  `ZCODE_OFFICIAL_MCP_DEV_TRUSTED_ORIGINS`). It records, per request, the path, the JSON-RPC method, the identity header
  names and the `Authorization` value (a fake token). Unknown paths get an empty successful envelope, never a 401.
- The fake login is a credential store with an OAuth zai profile and `zcodejwttoken` `mock-token`. The Host re-reads the
  store for every identity request, so the spec signs out by removing `zcodejwttoken` and signs in again with
  `mock-token-relogin` (file lock plus atomic write, as `credentialFault`). No real account, no real token.
- Model traffic is replayed from hand-written fixtures (`fixtures/upstream/plugin-management/official-auth-*.json`,
  cases in `fixtures/cases/plugins/`): a tool call, then a final text, per turn.

  11.1 What each spec asserts:

- `official-auth-image-search`: four turns in one conversation. Signed in: the `tools/call` carries `Authorization:
Bearer mock-token` and the tool result reaches the model. Signed out: the call still goes out with no identity header at
  all and the model gets the server's `not authenticated` error. Signed in with another token: the call carries the new
  token and the number of `initialize` requests did not grow (no reconnect). Server answers 401 to `tools/call`: exactly
  two attempts (one retry), and the model gets "official MCP rejected the current credential". Only `tools/call` is gated
  in the fixture so the connection itself survives the phases.
- `official-auth-sites-command`: a Bash child of the session reads `ZCODE_OFFICIAL_ENDPOINT` and
  `ZCODE_OFFICIAL_ENDPOINT_TOKEN` and requests `/api/v1/sites` over the socket (what `zcode-site.mjs status` does). With
  the session token: 200, the fixture saw `Authorization: Bearer mock-token` and `X-ZCode-App-Version` (added by the
  endpoint). With a token the endpoint never issued: 403, `X-ZCode-Official-Endpoint-Error: invalid`, nothing reached the
  server. This stands for "a token from another session": a second session's token is not cheap to obtain in one
  conversation. Signed out: 401 with `unauthenticated`, nothing reached the server.
- `official-auth-sites-panel`: the plugin store opens the Sites panel in the plugin sandbox; the stdio server reads
  `zcode-site://sites` with `params._meta["com.zcode/official-mcp-auth"]`, so the fixture sees `GET /api/v1/sites` with the
  fake bearer and the panel shows the fixture site. In this spec nothing else talks to the endpoint, so every request on
  that path comes from the plugin process.

  11.2 Differences between the agents seen in these specs:

- The text of the tool error for a rejected credential is the same, but Rust prefixes it with `MCP error -32603: `. The
  spec pins only the common part.

## 12. Decisions (2026-11-29)

1. Option B for both plugins, with the command endpoint in the helper (E1), in one PR. No Rust-hosted variant.
2. The target origin (Q3). The Host resolves the origin it trusts with `resolveRuntimeZCodeEndpointOrigin(process.env,
{overrideOrigin: settings.zcodeEndpointOrigin})` (`packages/services/src/node.ts:1484-1487`). At every agent spawn it
   injects that resolved value as `ZCODE_BASE_URL` into the agent's env (`buildAgentEndpointOriginEnv`,
   `node.ts:2754`, `runtime-tools/agentProxyEnv.ts:87-112`); `ZCODE_BASE_URL` is the highest-priority env key of
   `resolveRuntimeZCodeEndpointOrigin`, so the agent computes the same origin from env alone. The Rust agent is spawned
   with the same env and the helper is its child, started on top of the inherited env, so the helper calls the same
   function over `process.env` and gets the Host's value. Nothing extra is needed. The helper uses exactly Node's
   expression for both the trust registry and the stdio origin. Like Node, a Settings change takes effect at the next
   agent start; until then a mismatch only fails closed. Pinned by the helper test that sets `ZCODE_BASE_URL` and
   checks the `targetOrigin` the Host receives.
3. Workspace identity (Q4). Rust sends `workspaceIdentity` end to end: the helper gets it in `helper/mcp/connect` and
   `helper/session/open` (from the session's store row), remembers it under the workspace key, and the Host request
   carries it with the key `workspaceIdentity?.trim() || workspacePath`. The helper never derives an identity from the
   path. Known difference: Node's agent has no identity source at the pool level and falls back to the path in the
   audit context (`official-mcp-auth-port.ts:34-47`); under Rust the identity is present when the session has one.
4. TUI and `-p` keep these plugins skipped, with no notice (Q5).

## 13. What was built

### 13.1 Owners and event order

```mermaid
sequenceDiagram
  participant T as Turn / Bash (Rust)
  participant R as Rust agent
  participant H as Node helper
  participant D as Desktop Host
  participant S as zcode-server
  Note over R,H: Rust names a workspace to the helper at connect / session open (remembered by key)
  T->>R: tools/call (image_search or sites)
  R->>H: helper/mcp/send
  H->>H: Node adapter: origin and trust check
  H->>R: interaction/requestOfficialMcpAuthHeaders (requestKey, workspace with identity, pluginId, mcpKey, targetOrigin)
  R->>R: strict schema check, workspace key known?
  R->>D: same params without requestKey (bounded, after the attach acknowledgement)
  D->>D: route by workspace key, origin second check, resolve (no cache)
  D-->>R: {ok, headers} or {ok:false, reason}
  R->>R: rebuild answer from known fields
  R-->>H: answer (a failure is official_auth_unavailable)
  H->>S: http: headers on the request; stdio: _meta on the message
  S-->>H: response
  H-->>R: helper/mcp/message
  R-->>T: tool result
  Note over T,H: Commands: Bash asks the helper once per session for the endpoint env, runs with it; the script calls the endpoint, which asks the Host the same way with consumer plugin-command
```

Owner of the credential: the Desktop Host. Owner of a header in transit: the helper for one request. Owner of the
endpoint token: the helper's endpoint (issuer), Rust (per-session cache, released on session close).

### 13.2 Before and after

| Case                                          | Before                                               | After                                                        |
| --------------------------------------------- | ---------------------------------------------------- | ------------------------------------------------------------ |
| `image-search` and `zcode-site` with a helper | skipped (`OfficialAuth`)                             | loaded, helper-hosted, identity per request                  |
| helper pool                                   | no `officialMcpAuth`: official servers failed closed | `officialMcpAuth` from env, Host client through Rust         |
| helper Host client                            | browser pair only                                    | browser pair and `interaction/requestOfficialMcpAuthHeaders` |
| `/site-*` commands and `site-deploy`          | no endpoint env under Rust                           | env pair per session, endpoint in the helper                 |
| plugin-host plugin with an official server    | skipped                                              | loaded with all servers helper-hosted                        |
| no helper (TUI, `-p`)                         | skipped                                              | skipped (unchanged)                                          |

### 13.3 Changes by process

- Rust `ext` (`plugins/select.rs`): an `OfficialAuth` or `PluginHost` dependency is served when a helper exists;
  `needs_official_auth` is gone.
- Rust `protocol-zcode`:
  - `fork/helper_official_auth.rs`: the relay (strict params, workspace known, rebuilt answer, every failure is
    `official_auth_unavailable`, 30 s bound, log lines carry ids only).
  - `fork/node_helper_requests.rs`: dispatches the helper request with the cancel path.
  - `fork/helper_answers.rs`: the Server answers it through `ask_host`.
  - `fork/node_helper.rs`, `node_helper_mcp.rs`, `node_helper_sessions.rs`: the set of workspace keys Rust named to the
    helper.
  - `fork/node_helper_endpoint.rs`: `official_endpoint_env` (cache per session and helper generation, only the two
    endpoint variable names accepted), `official_endpoint_release`, the gate `official_endpoint_wanted` (a session
    with a `plugin:zcode-site:*` helper-hosted server), and `SessionCommandEnv` for `NodeHelper`.
- Rust `kernel-api`: the `SessionCommandEnv` trait and `MachineEnv::with_decorated_commands`.
- Rust `env-local`: `SessionEnvCommands`, the local `Commands` with the per-session overlay for foreground and
  background commands of a session (not hooks, sockets or session-less commands).
- Rust `cli` assembly: with a helper and a local primary env, the machine's commands are decorated.
- Node helper (`bootstrap/src/fork-rust-helper`): `official-auth.ts` (pool option, Host client allowlist, endpoint),
  `runtime.ts`, `server.ts`, `mcp-host.ts`, `f3-protocol.ts`; `official-command-endpoint` gets `release(sessionId)`.
- Host: none.

### 13.4 Known differences from Node

- The endpoint has no session observer, so the `site_deploy` session feature header is not set under Rust (Rust has
  no session features header). The deployment itself is unaffected.
- Workspace identity is sent when the session has one (see 12.3).
- The identity request has one more hop (helper, Rust, Host).
- Official-auth plugins load only on the desktop app-server with a helper; Node loads them without one. Rust has no
  Host to ask elsewhere.
- A plugin that is not in the official marketplace and declares `auth` is not helper-hosted (Node parses `auth` for any
  plugin). Not part of this change.

- Classification is unchanged for every plugin that has no official-auth server: `node_dependency` itself is not
  touched, and a plugin-host plugin without an auth server is `PluginHost` with and without a helper, as before. Only
  the one case that was skipped on purpose with a helper (a plugin-host plugin with an auth server) now loads.
- The default-enabled list in `select.rs` equals Node's `DEFAULT_ENABLED_OFFICIAL_PLUGIN_IDS`
  (`packages/shared/src/plugin-marketplaces.ts:41`) at 13 ids; `zcode-site` was the only one missing, so it was
  `Disabled` before admission. The Host does not need to enable it.

### 13.4a Security notes

- Provenance: any admitted plugin whose `.mcp.json` or `plugin.json` declares `auth: {type: "zcode_official"}` gets
  official provenance in the helper, whatever its marketplace, exactly as in Node (`adapters/src/plugins/mcp.ts:208-289`,
  `mcp-official-auth.ts:42-47`). Trust for the credential is the target origin, not the plugin (see 2.1), and a stdio
  plugin that declares it receives the identity headers in `_meta` and so is trusted code. Rust now inherits this: an
  admitted third-party plugin that declares `auth` can ask for identity through the helper. The helper only hosts such
  a server when Rust admitted the plugin (workspace trust and enablement as for any plugin); `select.rs` itself serves
  the official marketplace's auth plugins, as before.
- The relay checks the key rule (`workspaceKey == workspaceIdentity?.trim() || workspacePath`, same params) and that the
  key is in an insert-only set of the workspaces Rust gave the helper. The set is not pruned during the process (one
  short string per workspace); Node's agent has no such set. The helper reports the workspace's own path, not an
  execution worktree's, so the rule holds for worktree sessions (a known difference: Node reports the worktree path in
  the audit context).
- The endpoint env is asked for only when the session's own workspace catalog has the helper-hosted zcode-site server
  (never the process-wide catalog). Its token is released only when the session is really gone: `/clear` and `/resume`
  close with `forget = false` and keep background commands, so their token stays valid; a release during a pending ask
  wins over the late answer, which is released at once and not cached.
- The dev stdio tap (`scripts/dev/zcode-stdio-tap.mjs`) redacts the reply to `interaction/requestOfficialMcpAuthHeaders`
  (found by request id, both directions), as it does for the credential cipher.

### 13.5 Test map

- Rust `select_tests.rs`: AO-01, AO-02 (zcode-site loads with no `enabledPlugins` entry).
- Rust `helper_official_auth_tests.rs`: AO-03 to AO-05 and AO-07 (log capture over every outcome).
- Rust `node_helper_requests_tests.rs`: AO-06 (only the known helper requests are answered), cancel of a relayed request.
- Rust `node_helper_endpoint_tests.rs` and `env-local/src/session_env_tests.rs`: the endpoint env, release, gate, only two
  names accepted, foreground, background, user, hook and session-less commands.
- Node `tests/fork-rust-helper/official-auth.test.ts` (fork manifest): AO-10 to AO-15 and the env cases, and a scan of
  the helper's log directory and storage for the fake token.
- Desktop E2E: AO-20 to AO-24 and AO-26, section 11 and the table in section 10. AO-25 is not covered.
