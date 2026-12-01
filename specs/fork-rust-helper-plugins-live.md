# Rust: a helper plugin change reaches the process-root workspace

Status: implemented on `fix/rust-helper-plugins-live`.

Closes the open item "a plugin installed or enabled through the Node helper is live in the process-root workspace
only after an agent restart" (`specs/fork-rust-node-helper.md`, Acceptance scenario 1;
`specs/fork-node-agent-removal.md`: "a process-wide re-select, as Node does").

## Node evidence

What Node does after `plugins/install`, `plugins/uninstall`, `plugins/update`, `plugins/setEnabled`,
`plugins/restoreBuiltin`, `plugins/configure` and the marketplace add/remove/update calls:

1. The Host sends them to a dedicated control-plane agent, not to a session agent
   (`packages/services/src/zcode-agent/zcodeAgentService.ts`: `getPluginManagementClient()` goes through
   `pluginProcessManager` on `.zcode/plugin-workspace`).
2. That agent writes the plugin files and then invalidates two caches of its own process, after the request settled
   (`apps/zcode-cli/packages/bootstrap/src/zcode-protocol/server.ts`, `changesPlugins` in the `finally` block, over
   `PLUGIN_PREPARATION_MUTATION_METHODS` in `server-types.ts`; the helper does the same in
   `fork-rust-helper/server.ts`, `dispatch`): `pluginPreparation.invalidate()` (the official-plugin seed cache) and
   `pluginDiscovery.invalidate()` (the suggested-plugin catalog). Nothing else is refreshed in that process.
3. The Host's `onMutationSucceeded` (`packages/services/src/plugins/pluginManagementService.ts`) feeds only the UI
   extension inventory (`windowHostExtensions.refreshInventory`).
4. No session agent is told. Skills, commands, agents, hooks and MCP servers of a session come from the app config
   that the session app builds when it is constructed (`bootstrap/src/app/create-app.ts`:
   `createConfigWithPluginMigrations(...)`, which reads the plugin store and the enablement files). So a change
   applies to sessions that are created or resumed afterwards. A session that is already open keeps what it
   started with. The one exception is the tool-driven `SuggestPluginInstall` activation, which reloads its own
   session (`plugin-discovery-port.ts`, `requestPluginSessionReload`); it is not part of this change.

Node has no special "process root": every workspace goes through step 4.

## Rust before

- The Host runs the same split in Rust mode: the plugin-workspace process is a Rust agent that forwards `plugins/*` to
  its Node helper. The session agent that hosts the sessions never sees the call, so a trigger after the helper call
  would run in the wrong process.
- Non-root workspaces re-read their layer at every session open (`WorkspaceLayer::load`,
  `specs/fork-rust-workspace-plugins-mcp.md` "As built: session-open re-read"), which is step 4.
- The workspace the process was started in (the process root) returned early in `load_for` and `reload`: its plugin set,
  skill roots, agent files, hooks and MCP servers are read once in `Ext::start`. A plugin change reached it only
  after a restart.

## Design

The session-open re-read covers the process root too. No second reload path, no trigger on the helper call.

- Owner: `WorkspaceLayer` stays the one owner of a workspace's plugin set. The process root gets a slot only when
  its re-read differs from the set `Ext::start` loaded (the baseline, noted by `Ext::start` through
  `WorkspaceLayer::note_process_plugins`).
  - Equal to the baseline and no slot yet: nothing is installed. The process group keeps serving, no group
    starts, no hooks are re-registered.
  - Different: the normal epoch install puts a slot (plugin set, hooks sink, passive template group). From then on
    the existing consumers resolve the root like any workspace: skills (`set_workspace_layer`), agent files
    (`set_workspace_files`), hooks (`register_workspace_plugins`, same `project_key`), helper admission
    (`plugins_for_session`, `plugins_for_workspace`), MCP (`WorkspaceMcp::for_session`).
- Surface: only the desktop app-server (`Extensions::node_desktop`, copied to `ExtConfig::process_reread`). The TUI
  and `-p` serve one session from the process group and keep the early return.
- Loader: for the process root the cli loader applies the process's `--settings` layer, like the startup read, so an
  unchanged set compares equal. Other workspaces still ignore it.
- MCP isolation (`specs/fork-rust-mcp-isolation.md`): a session that resolves to the process group on a root-key
  workspace is pinned to it (`WorkspaceMcp::process_key`). Without the pin, an open root session would fork a manager
  from the new template on its next snapshot, which Node does not do. A pinned process group is never shut down by
  `release`. Isolation `workspace` servers still share one connection per key through the hub.

### New sessions and running sessions

| Consumer                                     | New session after the change                 | Running root session                        |
| -------------------------------------------- | -------------------------------------------- | ------------------------------------------- |
| MCP servers                                  | new slot's template, one manager per session | keeps the process group (pinned), like Node |
| Skills, agent files, hooks, helper admission | new slot's set                               | read the slot per call, so they follow it   |

The last row is an existing divergence shared with every non-root workspace (the skill roots, agent files and helper
admission read the layer's slot per call, `specs/fork-rust-workspace-plugins-mcp.md` "As built: layer reload").
Node keeps these per session app until the session restarts. This change does not widen to fix it.

### Known limit

The process assembly reads `storage.dir` from all config layers, the workspace view from the trusted layers only
(`plugin_view`). A root whose project config declares an untrusted `storage.dir` or `plugins.dirs` can compare
unequal to its baseline at the first open and get a slot with the trusted view. That is the view every other
workspace already gets.

## Event order

```text
Host install -> plugin-workspace agent (helper writes files, invalidates its caches)
new session S2 (root) -> kernel open -> WorkspaceLayer::load(root)
  -> re-read differs from baseline -> epoch install: slot, template group, hooks sink
  -> S2's first snapshot: for_session forks a manager from the template
running session S1 (root, pinned to the process group at its first snapshot) keeps its MCP servers
```

## Acceptance

1. A plugin installed after the agent started shows its skill, agent files, hooks and MCP server in a task that is
   created in the process-root workspace, without a restart. A task that was already open keeps its MCP servers.
2. With no plugin change nothing differs from before: no extra group, no hooks re-registration.
3. TUI and `-p` are unchanged.

## Tests

Rust unit tests (`ext`, `workspace_layer_tests.rs`, `mcp/workspaces_tests.rs`):

- a root re-read that equals the baseline installs nothing and starts no group;
- a root re-read that differs installs a slot, a group and fires the hooks sink once;
- a root session opened before the change keeps the process group, one opened after sees the new servers;
- releasing a session pinned to the process group does not shut the process group down;
- without `process_reread` (TUI, `-p`) the root is never loaded.

`cli` `workspace_layer_tests.rs`: the loader applies the `--settings` layer for the process root only.
