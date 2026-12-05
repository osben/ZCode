# Rust MCP `isolation` (session or workspace)

Status: implemented on `feat/rust-mcp-workspace-isolation`.

This spec supersedes design point 1 of `specs/fork-rust-workspace-plugins-mcp.md` ("MCP connections isolate per
workspace, not per session"). Rust now follows Node: the default is one connection per session, and a server shares
its connection only when its config says `isolation: "workspace"`.

Decision: the user approved this on 2026-11-30. Rust MCP follows Node, with one process per session by default and
sharing only for servers that declare `isolation: "workspace"`, at the cost of more child processes in the shared
runtime.

## Background

Upstream 4.1.2 added a settings checkbox "Share process across sessions in this project". It writes
`isolation: "workspace"` into an MCP server config. Node already honors the field
(`apps/zcode-cli/packages/adapters/src/config/schema.ts`: `isolation: z.enum(["session", "workspace"]).optional()`;
`adapters/src/mcp/pool.ts`: `mcpIsolation = config.isolation === "workspace" ? "workspace" : "session"` and
`connectionKey`). The Rust port parsed nothing and shared every server per workspace group.

## Node reference

- Pool key: `[serverName, scope, mcpConfigKey(config)]`. Scope is the lease id for session isolation, and
  `workspaceKey + workspaceKey option` for workspace isolation, with `workspaceKey = workspaceIdentity?.trim() ||
workingDirectory`.
- A session-isolated entry closes at once when its lease is released. A workspace-isolated entry closes after an idle
  grace (30 s) once its last lease is gone.
- Plugins: `isolation` is honored only for official-marketplace plugins (`plugins/mcp.ts`, `resolveMcpServerConfig`);
  other plugin servers stay session-isolated.
- `node_repl` is registered with `isolation: "workspace"` (`docs/mcp-stateless-node-repl.md`).

## Design

1. `McpServerOptions.isolation: McpIsolation` (`Session` default, `Workspace`). Parsed by the strict Node parser
   (`node_config.rs`; any other value makes the server invalid, like Node's enum) and, leniently, from `--mcp-config`
   (`parse.rs`). Plugin servers read it only when the plugin id ends with `@zcode-plugins-official`. The trust
   fingerprint (`cli/src/config/mcp_trust.rs`) already lists the key.
2. Owners. `WorkspaceMcp` keeps one group per workspace key as a passive template (it records the server list and
   connects nothing). `for_session` forks a manager of its own for the session from the template; `release` shuts it
   down. Print runs (one session) keep the old behavior: the group connects itself and is pinned.
   The process group (TUI, `-p`, sessions without a workspace) is unchanged.
3. `SharedConnections` (`ext/src/mcp/shared.rs`) is the pool for shared servers. Key: workspace key
   (`project_key(root)`, the key the groups use), server name, fingerprint (serialized transport and machine). A
   session manager opens a workspace-isolated server through `acquire`: the first session spawns it, later sessions of
   the same key join it. Each session gets its own `Client` handle (shared request ids, pending table and call list)
   holding a `Lease`, and its own notice queue fed by a pump task, so generations, reconnects and tool snapshots stay
   per manager.
4. Lifecycle. `Client::close` on a shared handle only releases the lease. The last release closes the connection. A
   connection that the server closes leaves the table and the pump forwards the close to every subscriber; the next
   acquire opens a new one.
   `McpManager::shutdown` closes every published client (an unshared one ends its process, a shared one gives its
   lease back), since dropping a `Client` does not close its transport connection.
5. Resource subscriptions on a shared connection are counted per connection: the server is asked to subscribe a uri
   once, and unsubscribed when the last session holding it leaves (`Lease::wire_join/wire_add/wire_leave`; a lease
   release drops that session's holds). Each session still keeps its own subscriber registry and receives the
   fanned-out notices. Node's pool keeps one adapter per shared connection, so its registry is connection-wide; this
   gives the same wire behavior. A cancelled first request that raced with another session's join can release that
   session's hold (rare, accepted).
6. Helper-hosted servers (`NodeHelper`) are always shared, as they were when a group served all sessions of a
   workspace.

## Event order

```
session open -> for_session -> fork manager from template -> start(servers)
  session-isolated server: connection::open (own process)
  workspace-isolated server: SharedConnections::acquire(key) -> spawn once, then join
session close -> release -> manager.shutdown -> handles dropped -> leases released
  last lease -> close connection
```

`release` runs only when the session's kernel actor ends (`SessionScoped::released`). Every protocol path that unloads
a session must end the actor, not only its bridge: `session/close` (any `expectedPersistence` that closes),
`session/lifecycle/stop|restart`, `session/releaseUnderDirectory` and draft discard. Node does the same through
`closeSessionRuntime`, which disposes the session app and its pool lease. Before 2026-12-02 a non-draft
`session/close` closed only the bridge, so a deleted task or a closed side chat kept its stdio servers alive until
the agent exited.

## Differences from Node (accepted)

- No idle grace: the shared connection closes when its last lease is released. A session that opens right after
  respawns it.
- An elicitation that a shared server sends is attached to the newest call registered on the connection, which can be
  another session's call.
- `/mcp reconnect` on a shared server restarts only that session's handle; the connection is replaced when the old one
  loses its last lease.
- The Rust parser keeps plugin `alwaysLoad`/`timeoutMs` ignored as before.

## Acceptance

- Two sessions of one workspace with `isolation: "workspace"` share one spawn; with the default they get two;
  different workspaces never share; closing one session keeps the shared connection for the other and the last
  release closes it; a list change reaches every session of a shared connection; a connection the server closed is
  reopened by the next session (`ext/src/mcp/workspaces_isolation_tests.rs`).
- `isolation` parsing and the default (`node_config_tests.rs`).
- A closing `session/close` of a stored session ends its kernel actor (`protocol-zcode/src/server_close_tests.rs`).
- Not verified here: a Desktop run with real stdio servers.
