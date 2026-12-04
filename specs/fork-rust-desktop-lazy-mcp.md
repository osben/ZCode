# Rust desktop app-server: lazy start of the process MCP set

Status: implemented on `fix/rust-desktop-lazy-mcp-start`.

## Background

On v4.0.0-fork.12 (ZCode Preview RS, 2026-12-03) every `zcode-rs app-server --stdio --surface desktop` process
started each configured stdio MCP server in the same second as the process itself. With the user's global
`hindsight` server and six agents this was six hindsight MCP server children (Node processes) at 82 MB each:

| Agent (process cwd)                                    | Runs sessions       |
| ------------------------------------------------------ | ------------------- |
| four project workspaces                                | when tasks are open |
| a temporary task folder `~/.zcode/workspace/<id>`      | sometimes           |
| the plugin-management lane `~/.zcode/plugin-workspace` | never               |

Cause: `Ext::start` (called from `assemble::run` through `Kernel::start_extensions`) hands the process set to the
process `McpManager`, and `McpManager::start` spawns a connection task per server at once. This is the TUI and `-p`
design (ext.md §3.3), and the desktop app-server inherited it.

Node: a workspace agent connects MCP servers when a session runtime is created (`core/src/runtime/agent-runtime.ts`,
`createMcpSession` in the constructor) or when `mcp/list` asks (settings, a separate `mcp-status` lane). The
plugin-management process opens no session, so it runs no MCP server.

## Rule

In the desktop app-server (`Extensions::node_desktop`, copied to `ExtConfig::lazy_process_mcp`) the process
`McpManager` registers every server of the process set as pending and connects none of them at start. They connect
through the existing deferred path (`Inner::wake_deferred`, introduced for helper-hosted servers in
`specs/fork-rust-node-helper.md`, "Lazy start"):

- the first tool snapshot of a session served by the process group (`snapshot`, `snapshot_where`), which is the
  session's first turn;
- an MCP status listing of the process group (`server_infos`);
- a wait for one server's connection (`wait_server_settled`, used by an MCP App that reopens from a saved
  conversation before the session's first turn).

A `reconcile` of a lazy manager that changes a known server resets it to pending and defers its reconnect the same
way (`manager_reconcile.rs`). Today only the `mcp/list` lane calls `reconcile`, and its manager is not lazy.

### Owners and event order

```mermaid
sequenceDiagram
    participant Host as Desktop Host
    participant Asm as assemble::run
    participant PM as process McpManager (owner of Server.deferred)
    participant Turn as query step / MCP App / status listing
    participant Srv as stdio MCP server

    Host->>Asm: spawn zcode-rs app-server --surface desktop
    Asm->>PM: set_lazy_start() (Ext::new, lazy_process_mcp)
    Asm->>PM: start(workspace, servers)
    Note over PM: every server: status CONNECTING, deferred = true, no task
    Turn->>PM: snapshot() / server_infos() / wait_server_settled()
    PM->>PM: wake_deferred(): swap the deferred flag once, take each Server.deferred
    PM->>Srv: spawn one connection task per woken server
    Srv-->>PM: connected (or failed), changed += 1
    PM-->>Turn: settled_snapshot re-takes the snapshot with the tools
```

`wake_deferred` is idempotent: the manager-wide `deferred` flag is swapped under no lock, and each server's own flag
is taken under the servers lock, so two concurrent wakes start each server once. A wake before the workspace is known
keeps the flag for the next wake.

The first turn already settles first connections before its snapshot (`query/src/step.rs`, `settled_snapshot`), so
the turn advertises the woken servers' tools the same way as before.

Unchanged:

- The TUI and `-p` connect at start as before (`lazy_process_mcp` is false there).
- Workspace groups and per-session managers (`WorkspaceMcp::fork_for_session`) connect when a session pins them, as
  before. They are separate managers, not the process manager, and are not lazy: a session that resolves to its own
  forked manager connects at the pin, which matches Node's start at session load. The lazy rule covers only the process
  set, which is what an agent holds while no session uses it.
- Servers declared `enabled: false` stay disabled. `/mcp enable`, reconnect and layer reloads keep their paths.
- The `mcp/list` lane (`app_workspace.rs`) has its own manager and connects as before.

## Divergence from Node

Node starts a session's servers when the session runtime loads. Rust now starts the process set on the session's
first turn, so the first turn in a workspace waits for the server's startup (for `hindsight`, about one second). A
process that never runs a turn (the plugin-management lane, a workspace whose tasks are only viewed) runs no MCP
server. Accepted by the user on 2026-12-03 for the memory saved (82 MB per idle agent per stdio server).

## Acceptance

1. A process manager with lazy start registers a stdio server as pending and spawns nothing until a snapshot.
2. The first snapshot wakes it once; later snapshots do not reconnect. A reload that changes it defers the reconnect to
   the next wake.
3. An MCP status listing wakes it, and so does a wait for the server's connection (MCP App reopen).
4. Without lazy start the stdio server connects at start (TUI and `-p` unchanged).
5. Live: a desktop app-server started with a configured stdio MCP server spawns no child until a turn runs.
