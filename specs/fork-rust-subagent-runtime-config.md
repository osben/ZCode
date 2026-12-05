# Rust agent: subagent runtime config from the Host (`subagents/readRuntimeConfig`)

Status: implemented in zcode-rs (`packages/rust-cli`). Parity row: `specs/fork-rust-agent-parity.md`, "Subagent runtime config".

## Background

The desktop Settings page owns the subagents a session may launch:

- the user's agents in `<storageRoot>/agents`;
- the project agents in `<workspace>/.zcode/agents`;
- the agents disabled in Settings (`disabledAgentIds` in `<storageRoot>/v2/agents-state.json`);
- the model chosen for the built-in `Explore` and `general-purpose` agents.

The Node CLI does not read those files when it runs under the desktop Host.

1. At session start it asks `session/requestRuntimePreferences` (scope `runtime-materialization`) and reads `subagentRuntimeConfigEnabled`.
2. When that flag is true, it asks the Host `subagents/readRuntimeConfig` at startup and again at the start of every parent turn. Each answer is the Host's resolved snapshot (`packages/shared/src/subagent-runtime-config.ts`):
   - `{kind: "ready", profiles, builtInModelSelectionOverrides, pluginAgentModelSelectionOverrides}`, where `profiles` holds only user and project profiles and the Host has already dropped the disabled user agents;
   - `{kind: "built-in-fallback"}` when the Host could not load a scope.
3. A failed read fails the turn (`createTurnAgentDefinitions`, core `subagent/definitions.ts`).

zcode-rs read `~/.zcode/agents` and the project directories itself and never asked the Host. So, on Rust:

- an agent disabled in Settings stayed available;
- the Settings model for `Explore` and `general-purpose` was ignored;
- a profile's full model selection (provider, model, reasoning level) was reduced to a model ID on the parent's provider.

## Owners

| State                                                          | Owner                                                                                 | Writers                                      |
| -------------------------------------------------------------- | ------------------------------------------------------------------------------------- | -------------------------------------------- |
| Profiles, disabled agents, built-in and plugin agent overrides | Host (Settings, `agents-state.json`, profile parse cache)                             | Settings UI only; zcode-rs never writes them |
| Whether the Host offers the snapshot, per root session         | `protocol-zcode` `HostSubagentConfig` (answer of `session/requestRuntimePreferences`) | that port, once per root session             |
| The snapshot a session's agents come from                      | `agents` `AgentCatalog`, keyed by root session, tagged with the run that read it      | the catalog, at most once per parent run     |
| Which agents a request sees                                    | `AgentCatalog::prepared_definitions` / `definitions_in`                               | derived, not stored                          |

The port is a kernel-api trait (`subagent_config::SubagentConfigSource`). Only the desktop app-server installs it (`frontends/app_server.rs`). The standalone CLI, the TUI and headless runs have no source and keep reading files.

## Event order

```
parent run R1 of root session S starts
  └─ query step context (run start) ── listings ──▶ AgentCatalog::prepared(S, R1)
        cache for S is not tagged R1 ──▶ SubagentConfigSource::read(S)
           ├─ gate for S unknown ──▶ session/requestRuntimePreferences {sessionId:S, scope:"runtime-materialization", workspace}
           │     ◀── {subagentRuntimeConfigEnabled: true}            (remembered for S)
           └─ subagents/readRuntimeConfig {sessionId:S, workspace} ◀── {kind:"ready", ...}
        cache[S] = (R1, snapshot)
  ├─ tool-round listings in R1 ──▶ cache hit (no request)
  ├─ Agent tool call in R1 (ToolUseContext.run = R1) ──▶ cache hit
  └─ child run of a subagent of S ──▶ root_of(child) = S ──▶ cache[S] as it is (no request)
parent run R2 of S starts ──▶ a new read; cache[S] = (R2, snapshot')
```

## Product rules

1. **Gate.** zcode-rs asks `session/requestRuntimePreferences` once per root session, with `{sessionId, scope: "runtime-materialization", workspace}`, and reads only `subagentRuntimeConfigEnabled`.
   - JSON-RPC `-32601` or `-32020` means the Host does not offer it. Like Node's compatibility fallback, zcode-rs treats that as "disabled" and remembers it.
   - Any other error or the 15 s timeout fails the read and is not remembered: the turn fails and the next turn asks again. The error keeps the Host's JSON-RPC code and message.
   - A Host that promised the attach acknowledgement (`ZCODE_HOST_ATTACH_ACK=1`) drops reverse requests sent before it. Like the credential cipher (`cipher.rs`) and the request headers (`headers.rs`), both requests first wait for the acknowledgement inside the same 15 s bound. If it does not arrive, nothing is sent and the error names the attach (`the host did not acknowledge the attach in time before <method>`), not the request.
   - A desktop-attached remote Host answers without the flag (it has no reader, `services/src/node.ts`), so zcode-rs keeps reading files there.
2. **Read.** When the gate is open, zcode-rs sends `subagents/readRuntimeConfig` with `{sessionId, workspace}`, where `sessionId` is the root session, and a 15 s timeout (`ZCODE_SESSION_RUNTIME_PREFERENCES_REQUEST_TIMEOUT_MS`).
   - Both replies are validated against the App's zod schemas (inbound `replies`, generated by `scripts/fork-rust-agent/inbound-schema.mts`).
     The profile schema's `.readonly()` arrays carry the JSON Schema annotation `readOnly`, which the validator (`protocol-core` `schema.rs`) accepts and ignores.
   - A profile whose `source` is `built-in` is invalid. The schema's refinement is not representable in JSON Schema, so the Rust side checks it.
   - So is a model selection (a profile's, a built-in override's or a plugin override's) whose `providerId`, `modelId` or `options.reasoningLevel` is blank after trimming: Node's `modelSelectionSchema` is `z.string().trim().min(1)`, so the whole reply fails to parse. JSON Schema cannot say "non-empty after trimming" either.
   - A transport error, a timeout or an invalid reply fails the read.
   - The `workspace` ref is the one `headers.rs` sends: `workspacePath` and `workspaceKey` are both the session's workspace path.
3. **Cadence.** The snapshot is read at most once per parent run, at the run's first catalog lookup (the run-start listing). The rest of that run uses it: the tool-round listings, the Agent tool and the compaction listings.
   - A subagent's runs use the latest snapshot of their root session and never send a request. Node children read `get()` and do not prepare their own.
   - A lookup without a run (compaction, `/context` usage) uses the cached snapshot. Only when there is none does it read once.
   - Only a main-thread run is a parent turn. A compaction's summary run and a side request (title, WebFetch summary, prompt hook) run with a fresh run id, but their lookups use the cached snapshot like a lookup without a run, and the parent run's next lookup still does not read.
   - This matches Node's order. Node's `get()` returns the last prepared snapshot and `prepareAgentDefinitions` runs at turn start (core `subagent/definitions.ts`, `runtime/methods/turn.ts`). A manual `/compact` returns before that step, and the `/context` preview reads the last snapshot (`runtime/context-composition/preview.ts`). In zcode-rs an in-run auto-compaction comes after the run-start listing (`query` `run`: `start` before the loop's `before_request`), so it reads that run's snapshot.
4. **A failed read fails the turn.** The run-start listing returns the error (`OrchestrationError::Failed`), so the parent run ends with it, as in Node. The cached snapshot is kept and not used for that run. An Agent call that has to read (a cache miss) and fails returns the error as its tool result.
   - A lookup that cannot fail (`/context` usage, the runtime's agent catalog for the app) logs the failed read as a warning and uses the agent files.
5. **Catalog from a `ready` snapshot.**
   - Layers, in order (a later layer replaces an agent with the same name):
     1. the built-ins, with the Settings overrides applied;
     2. the plugin agents;
     3. the snapshot's profiles, in the Host's order.
   - Under `node_desktop`, the built-in `general-purpose` and `Explore` system prompts are Node's
     provider-visible prompts. The TUI and headless surfaces keep the lean zcode-rs prompts.
   - The files in `~/.zcode/agents` and the project directories are not read. The Host's project scope is `<workspace>/.zcode/agents` plus the session's additional directories, so Rust's walk from the cwd up to the git root no longer applies on this path.
6. **Catalog from `built-in-fallback`.** The built-ins only, without overrides and without plugin agents (Node `create-app.ts`).
7. **Built-in overrides.** `builtInModelSelectionOverrides.Explore` and `["general-purpose"]` set the full model selection of that built-in before the merge. A user or project profile with the same name still replaces the built-in outright.
   - **Plugin agent overrides.** `pluginAgentModelSelectionOverrides` is keyed by Node's plugin agent state id, `plugin:<plugin id>:<bare name, trimmed and lowercased>` (`createPluginAgentStateId`). The plugin id is the loaded plugin's `<name>@<marketplace>` (`<name>@inline` for `--plugin-dir`); the bare name is the agent file's frontmatter `name`, or the file name when there is none, without the namespace segments of the agent type. A matching entry sets that plugin agent's full model selection, replacing a `model:` it declares (Node replaces the whole selection before it adds the bare-name alias, `resolvePluginAgentProfiles`).
   - The overrides apply only with a `ready` snapshot; `built-in-fallback` has no plugin agents at all.
8. **Profile → agent definition.**
   - Fields that carry over:
     - `name` becomes the agent type;
     - `description` becomes the listing text;
     - `systemPrompt` is copied verbatim;
     - `tools`, `disallowedTools`, `maxTurns`, `background` and `permissionMode` carry over (a `maxTurns` above `u32::MAX` becomes `u32::MAX`: Node's schema has no upper bound, so it stays a limit);
     - `modelSelection` becomes the agent's full selection.
   - A `permissionMode` value zcode-rs does not know is ignored.
   - `injectAgentsMd` carries over (rule 15).
   - Not used:
     - `path` and `color`: the Node runtime does not read them either (`color` is set only on the built-in profiles in core `subagent/profile.ts`; the Settings page reads it from its own files).
     - `memory`, `skills` and `mcpServers`: see rules 16–18 (the open gaps, now implemented one by one).
       - `memory`: Node loads the agent's persistent memory into its prompt (`loadPersistentAgentMemory`, core `runtime/methods/subagent.ts`) and adds the memory tools (`projectPersistentAgentMemoryTools`, `runtime/agent-runtime.ts`).
       - `skills`: an allowlist, not a preload. Node adds the `Skill` tool and limits the child's skill listing and loads to the granted skills (`runtime/methods/subagent.ts`, `resolveSubagentSkillGrants`).
       - `mcpServers`: Node scopes the child's borrowed parent MCP servers to the listed names (`runtime/methods/subagent.ts`, `createBorrowedSubagentMcpAccess`).
9. **Model selection of a subagent with a full selection.**
   - The child runs on that provider and model, with the selection's reasoning level. The Agent tool's `effort` input (when given) replaces the reasoning level.
   - A plugin agent's file `effort:` does not: Node's profile has no effort, so a Settings override's reasoning level is the whole intent. The override clears the file's `effort` (at spawn and on a resume). Without an override the file's `effort` stays, as before.
   - The account connection follows the parent only when the provider is the same; otherwise it is left for the platform to pick, like an App selection.
   - **Up-front check (desktop).** Node resolves an agent's own selection before the child starts (core `runtime/helpers/subagent-selection.ts` `resolveSubagentSelection`, through the Host's `resolveEffectiveModelSelection`). On the desktop (`node_desktop`) zcode-rs checks the definition's selection (a Host profile's `modelSelection` or a built-in override, which Node also applies as the profile's `modelSelection`) against the model catalog, before the merge with the parent connection and the `effort` input:
     - no catalog entry with that provider: `provider-not-found`;
     - the provider has no such model: `model-not-found`;
     - no reasoning level: `reasoning-level-missing`;
     - a level the model does not offer: `reasoning-level-not-supported`.
   - On an issue the Agent call fails with Node's text `Cannot start subagent: <message> [reason=<reason>; selection=<provider>/<model>]`, with Node's messages (for example `Model unavailable / 模型不存在或不可用`). As in Node (the session-ready gate in core `subagent/runner.ts`), the call itself fails, in the foreground and in the background: no child session, no background task, no model request, and the parent's model is not used instead.
   - A SendMessage resume (rule 13) checks the current definition the same way and fails the SendMessage call with the same text; the agent keeps its old state, as Node restores its previous task.
   - Not checked, as in Node: an agent with no selection (it inherits the parent's) and a `model` from an agent file.
   - Remaining differences: Node remaps an account-plan provider to the single current account (otherwise `account-connection-unavailable`) and maps a legacy reasoning level before it reports `reasoning-level-not-supported`; zcode-rs matches the catalog's provider and model as given and does neither. Node also hides a hidden provider; the zcode-rs catalog already leaves those out. There is no check outside the desktop or without a model catalog (an explicit API key).
10. **Incognito.**
    - Without custom agents, a session sees the built-ins and no request is sent.
    - Without plugins, the snapshot is still read and the plugin layer is dropped.
11. **Cache lifetime.** A session's cached snapshot and its remembered gate are dropped when the session closes (the runtime's per-session release, `SessionScoped::released`). A reopened session asks the gate and reads the snapshot again, as a Node runtime does at startup.
12. **Sessionless lookups.** `AgentCatalog::definitions(workspace)` serves the TUI and headless agent lists and has no session to key a snapshot on, so it reads files.
13. **A SendMessage resume re-resolves the agent (desktop).** Node resumes a finished agent from the current profiles (`resumeTerminalAgentInBackground`, core `subagent/runner.ts`). On the desktop (`node_desktop`), zcode-rs does the same when SendMessage restarts a finished or parked agent:
    - It looks the agent type up in the parent's current catalog (the same lookup as the Agent tool, so in a parent run it uses that run's snapshot).
    - When the type is gone (removed, renamed or disabled in Settings), the call returns Node's text `Cannot resume local agent <agentId>: profile <agentType> is unavailable.`. The result is not an error, and no run starts.
    - When the type is found, the resumed run uses the current definition: its prompt, tools, maximum turns and permission mode, and the model from its selection (or the parent run's current model when it has none). Node's Agent tool has no `effort` input, so a resume keeps no per-call reasoning level.
    - The resume stores the model and the permission mode it runs with in the child session when they differ from the stored ones (`ModelSelected`, `ModeChanged`), so reopening the child shows them. Node stores the resumed selection on every resume (`persistRuntimeModelSelection`, core `runtime/methods/subagent.ts`).
    - A failed Host read returns the error as the tool's result (rule 4).
    - The TUI keeps the definition the agent started with. So do the restarts SendMessage does not start: a parked agent woken by a notice, and a message that arrived after a stop and resumes the stopped run once it settles.
14. **No `Plan` agent on the desktop.** Node has two built-in agents, `general-purpose` and `Explore` (core `subagent/profile.ts` `normalizeAgentProfiles`). Under `node_desktop` the zcode-rs catalog leaves out its own built-in `Plan` on every path: a `ready` snapshot, `built-in-fallback`, the agent files and incognito without custom agents.
    - `subagent_type: "Plan"` is then an unknown type, with Node's text `Agent type 'Plan' not found. Available agents: …` (core `subagent/runner.ts`). A profile named `Plan` is an ordinary agent.
    - The TUI and headless runs keep `Plan`.
15. **Project instructions of a subagent follow `injectAgentsMd`.** Node gives a child the AGENTS.md instructions unless its profile says `injectAgentsMd: false` (core `runtime/methods/subagent.ts`); only the built-in `Explore` says so (core `subagent/profile.ts`), and a user or project profile named `Explore` is not the built-in (`isBuiltInExploreAgentProfile` checks the source).
    - zcode-rs carries the flag on the agent definition: true for the built-in `general-purpose`, false for the built-in `Explore` (and the TUI's `Plan`); a Host profile or an agent file takes `injectAgentsMd` (a boolean or the strings `true`/`false`, as Node's parser), true when absent.
    - A child whose definition has it false gets no rule files, nested rules or git status, which is what the built-in `Explore` lost before by name. The decision no longer looks at the agent's name, so a profile named `Explore` keeps them.
    - It applies on both surfaces (the TUI as well), as in Node.
    - The child's auto-compaction follows it too. In Node the child runtime's context builder has no user instructions at all, compaction included. In zcode-rs the child run carries the flag (`QueryRequest::inject_agents_md`) into its compaction request and the summary run, so the summary request does not re-announce the rule files or the session context.
    - Git status: Node gives no child the git status (the child's `createSubagentContextBuilder`, core `runtime/methods/context.ts`, has no project context). On the desktop (`node_desktop`, `ContextConfig::subagent_git_status` off) no zcode-rs subagent gets it either, whatever its `injectAgentsMd`, and neither does a child's summary request; the main thread keeps it. The TUI keeps it for a child with the flag on.
    - The desktop child model announcement uses Node's provider-qualified form:
      `You are powered by the model named <providerId>/<modelId>.` The TUI and headless surfaces keep the lean
      zcode-rs model-card announcement.
    - A desktop child gets no separate zcode-rs attribution reminder. Node's child context does not append one, so the
      date reminder remains immediately before the child task on the non-MCS path.

## Cache breakpoint on a mid-conversation system message

Node puts the message cache breakpoint on the latest **non-system** message (`finalizeLatestNonSystemMessageCacheControl`, core `runtime/helpers/provider-request-messages.ts`). Node's provider adapters map a message's cache control onto that message, so a system message never carries the breakpoint.

zcode-rs (`query` `normalize.rs`) now does the same on the cache-write path: the breakpoint goes on the last block of the latest message whose role is not `system`. A trailing system message (a mid-conversation reminder, or the `output_config`-only system message) is skipped.

The summary request (`skip_cache_write`) keeps its rule: the breakpoint goes on the message before the last stampable one (`skip_write_marker`). `stampable` still refuses thinking and empty assistant endings, because the provider rejects a cache marker there.

Tests: `query` `normalize_tests` `a_first_turn_folds_the_attachments_after_the_input` (the breakpoint is on the user message, not on the trailing system message) and `a_summary_request_marks_the_message_before_the_last` (main-loop expectation).

## RespondToCoordinator

Node: `apps/zcode-cli/packages/core/src/tool/handlers/respond-to-coordinator.ts`, the port in `subagent/coordinator-response.ts`, the parent-side carrier in `runtime/methods/subagent-messages.ts`, availability in `runtime/helpers/runtime-tools.ts` (`includeRespondToCoordinator`). Design: `docs/subagent-respond-to-coordinator.md`.

zcode-rs (`agents` crate, `respond.rs`) matches Node's contract:

- **Who has it.** Every subagent child (foreground and background, desktop and TUI), never the main thread. Node gives the port to every child spawn (`runtime/methods/subagent.ts`). It is added to the child's tool set whatever its `tools` allowlist says (Node `runtime-tool-allowlist.test.ts`), and a `disallowedTools` entry still removes it. It is not in the main registry: `FilteredTools` and `ForkChildTools` add it for child runs only.
- **Input.** Strict object: `summary` (1 to 200 characters) and `message` (1 to 20000 characters). Nothing else.
- **Routing.** The target is bound by the runtime, not by the model: the child's own agent id and the agent's parent session (`LiveAgent.parent`). On the desktop a subagent has no subagent tools, so its parent is always the main session. A child whose parent is another subagent queues the block in that subagent's mailbox (`Mail::SubagentMessage`, Node `enqueueSubagentMessage` on the parent runtime). The parent takes it at its next tool boundary as Node's `subagent_reply_steer` (`SteerSender::Subagent`, in a system-reminder). A parent that is not running gives a failed result (`Failure: the coordinator is no longer running`). Open gaps: a block still in the mailbox when the parent's run ends is reported and not resumed (`routing.rs` `settle`); the parent-parked path is not covered; no E2E covers a subagent parent yet.
- **Delivery.** Success means the message entered the parent session's signal channel (`Hub::subagent_message`). It does not mean the parent has read it. The channel keeps the message until the parent's session actor takes it: it is not background work and is not acknowledged (like a stall reminder).
- **Parent side.** The session actor queues it as a `next` item with source `subagent_message` (Node's carrier, user role, model-only). It is merged at the parent's next tool boundary, or it starts a turn when the parent is idle. The text is Node's `<subagent-message>` block (`formatSubagentMessage`, XML-escaped), without a response id.
- **Result.** Model text (capped at 4096 bytes):
  - success: `Response <responseId> was queued for the coordinator. Continue the current task unless the coordinator explicitly changed or ended it.`
  - failure: `Response <responseId> failed to queue for the coordinator. Continue the current task unless the coordinator explicitly changed or ended it. Failure: <error>.`
- **Tool metadata.** Deferred (`ToolSearch`), read-only false, concurrency safe, no approval, description `Respond to the coordinator that owns this subagent.` plus Node's model instructions.

Not covered: a subagent parent (see Routing), and the desktop renderer's display of the call (it already has `RespondToCoordinator` in `packages/ui`).

## Subagent `mcpServers`, `skills` and `memory` (rules 16–18)

These three fields come from an agent file's frontmatter (user, project and plugin scope) and from a Host profile (`subagents/readRuntimeConfig`). Node parses a plugin agent with the same profile parser as a user agent (`bootstrap/src/subagents.ts`, `permissionModeRestrictOnly`), so plugin agents keep all three fields; only `permissionMode` differs (Node restricts it; zcode-rs ignores it for plugins, as before).

### 16. `mcpServers` (allowlist of parent MCP servers)

- An empty or absent list is "not declared" (Node `?.length`): the child inherits every parent server, as before.
- A non-empty list scopes the child to those servers by name. The child borrows the parent's MCP connections even when its `tools` allowlist names no MCP tool (Node `shouldBorrowParentMcp`).
- Visibility: an MCP tool reaches the child only when its server is in the list. The scope applies to the child's tool set (`ToolRule`) and to its MCP view (`ScopedMcp`: the server statuses, the instructions and the wait), so a server outside the list is neither listed nor called. A call to such a tool is "not found" (Node says `outside visible scope`; the text differs, the outcome is the same).
- Tool-to-server matching is Node `servers_for_tool`: a tool belongs to the longest normalized server-name prefix (`mcp__<normalized server>__`) among the servers of the parent's live view. A tool whose owner is outside the list is out of scope; a tool with no known owner is out of scope.
- Required servers: a listed server still `pending` in the parent's view makes the call wait for the parent's first connections (`McpConnections::wait_for_first_connections`, bounded by the connect wait), as Node awaits `mcpStartupPromise`. Afterwards a listed server that is not `connected` fails the call with `Required MCP server is not connected: <names>` before the child starts. The same check applies to a SendMessage resume.
- Owner: the runtime's per-session MCP view (`ToolRegistry::mcp`/`mcp_for`) stays the single source; the scope is a filter over it in `agents/src/toolset.rs`. The child never owns the connection lifecycle.

### 17. `skills` (allowlist and grants, not a preload)

- Entries are resolved once at child start against the child's workspace discovery (Node `resolveSubagentSkillGrants`): a qualified entry (`name:x` or contains `/`) matches `qualifiedName` exactly; a bare entry matches `name` or `qualifiedName`, the first non-plugin match wins alone, and all-plugin matches are granted together. Entries that match nothing are logged once at warn (`subagent.skill_grants.unresolved`).
- Identity: a skill's physical identity is its directory (`Skill::dir`). Built-in skills have no directory and use `builtin:<name>`. Symlinked copies with one identity count once.
- Grants are frozen per run of the child. The run grants its identities before its first request (`SubagentSkillGrants::grant`, kernel-api) and drops them when the run ends, on every exit path (a guard in `agents/src/spawn.rs`). The skill catalog (`ext/src/skills`) keeps the grant per child session and filters its `skills_in` and `listing` results to it, so the child's Skill tool, its listing and its loads see the same set. A resume starts a new run and grants again.
- Discovery failure fails closed: the child starts with an empty grant set and a warn log (`subagent.skill_grants.discovery_failed`).
- The `Skill` tool is offered to the child whenever `skills` is declared and non-empty, even when the `tools` allowlist omits it (Node adds the tool with the grants). A `disallowedTools` entry still removes it.
- Official Computer Use skills (Node `FilteredSkillPort` with `cuaPolicy`, `computer-use-policy.ts`). A subagent child never has the official Computer Use plugin's skills, whether or not its profile declares `skills`:
  - Identity: a skill is official when it is a plugin skill of the plugin with id `computer-use@zcode-plugins-official` and lies under one of that plugin's skill roots (`PluginSkillRoot::official_cua`, set in `Plugins::skill_roots`; Node checks plugin source, plugin name, root containment and the declared qualified names). A third-party plugin that borrows the name `computer-use` is not official.
  - Enrolment: every child run is enrolled in the skill catalog before its first request (`SubagentSkillGrants::enroll`, a guard in `agents/src/spawn.rs` calls `forget` on every exit path), forks included. An enrolled child's `skills_in`, `find_in` and `listing` drop official skills first, then apply the grant if there is one, so a grant never brings one back.
  - Load: the Skill tool, for an enrolled child, answers a request that names an official skill (its call name, or a name without `:` that matches exactly one skill, which is official) with `Computer Use is not available in subagent` (`SkillCatalog::refuses_official`), not "Unknown skill". A bare name shared with another skill is unknown to the child, as in Node.
  - Start: a profile whose `skills` list has such an entry fails the Agent call and the SendMessage resume before the child starts, with the same text (`SubagentSkillGrants::computer_use_refusal`, `toolset::skills_refusal`).
  - Differences: Node checks the plugin's declared skill names from the reference catalog, zcode-rs checks the skills discovered under the plugin's roots (the same set unless a declared skill failed to load). The MCP half of Node's policy (an official CUA server in `mcpServers`, an official tool or `mcp__computer-use__*` in `tools`, and the exclusion of official servers from the child's borrowed MCP view) needs the official server names, which Node derives from the trusted server list plus the process-private CUA broker authority (`getCapturedZCodeCuaBrokerCredentials`). zcode-rs has no broker authority, so its official server set is empty, as in a Node process without the broker, and that half has no effect. It stays open until a broker exists.

### 18. `memory` (persistent agent memory)

- Values: `user`, `project`, `local`. Any other value is ignored.
- Enabled only when the runtime's agent memory is enabled (Node `isPersistentAgentMemoryEnabled`: memory enabled, `use !== false`, a storage root).
- Root (Node `resolvePersistentAgentMemoryRoot`): `user` is `<storageRoot>/agent-memory/<key>`; `project` is `<workspace>/.zcode/agent-memory/<key>`; `local` is `<workspace>/.zcode/agent-memory-local/<key>`. `<key>` is the agent type with every character outside `[a-zA-Z0-9_-]` replaced by `-` (empty becomes `unknown`).
- The root directory is created before the child's first request. The prompt is the agent's system prompt followed by the persistent-memory prompt, which embeds the `MEMORY.md` index (empty when missing). The prompt text is ported verbatim from `persistent-memory-prompt.ts`.
- Tools: when enabled, `Write` and `Edit` are added to a child whose `tools` allowlist is present (Node `withPersistentAgentMemoryTools`); a child without an allowlist already has them.
- Owner: the agents crate builds the child prompt (`agents/src/persistent_memory.rs`, verbatim Node text). The storage root and the flags come from the CLI config and the runtime: `features.memory` and `memory.use` (default on; the last layer that sets them wins, `cli/src/config/merge.rs`) and `opened.paths.root()`, the Node `storage.dir` that `storageRoot` takes (not its `cli` subdirectory). `rust_cli_agents::configured_root` returns the root only when both flags allow memory. `AgentsConfig::agent_memory_root` is that root, and a session that excludes memory (`IncognitoKey::Memory`) gets none per child run, as Node's `incognitoExcludes(…, "memory")` gate.
- The memory root is created and its index read through `rust-cli-fs` (the local storage IO rule); an index that cannot be read counts as empty.
- The index goes through `rust-cli-memory`'s index formatter (the Node `formatMemoryIndexContent` port).

### Tests and verification

- Each item's red tests land before its implementation: the toolset filter and MCP view for 16, grant resolution and the session filter for 17, the root resolution, prompt text and tool projection for 18.
- Node E2E: none exists for these three fields under `packages/desktop/test/e2e` (the matching `memory` specs cover the main session's auto memory). The box runs are recorded with that finding.

## Out of scope

- **Standalone CLI.** It does not honor `disabledAgentIds` the way the Node standalone CLI does (`bootstrap/src/subagents.ts` `readAgentState`).

## Acceptance

Unit tests:

- **`protocol-zcode`, gate.**
  - The gate request carries the root session, the scope and the workspace.
  - `-32601` and `-32020` mean disabled, and that answer is remembered (one request for two reads).
  - Another error fails the read and is not remembered.
  - A gate that answers without the flag means disabled.
- **`protocol-zcode`, read.**
  - The read request carries the root session and the workspace.
  - A `ready` reply maps to the snapshot with the full selections.
  - `built-in-fallback` maps to the fallback.
  - An invalid reply fails, and so does a `built-in` profile.
- **`agents`, catalog contents.**
  - A `ready` snapshot replaces the file layers: an agent in `~/.zcode/agents` and absent from the snapshot is not listed.
  - A plugin override keyed `plugin:<id>:<bare name>` sets that plugin agent's selection (a namespaced agent and a `model:` in its file included); another plugin's agent with the same bare name keeps its own model.
  - The built-in overrides set the selection, and a profile named `Explore` replaces the built-in.
  - `built-in-fallback` gives the built-ins only, without plugin agents.
  - With incognito custom agents excluded, no request is sent.
  - Without a source, the files are read.
- **`agents`, cadence.**
  - One parent run with two listings, an Agent lookup and a child's listing sends exactly one read.
  - The next run reads again.
  - After the session is released, the next lookup reads again (catalog), and the gate is asked again (`protocol-zcode`).
  - A failed read fails the listing; an Agent lookup that misses the cache returns the error.
  - A compaction or side lookup with a fresh run id does not read, and neither does the parent run's next lookup.
- **`agents`, spawn selection.**
  - A full selection replaces the provider, model and reasoning.
  - The `effort` input wins over the selection's reasoning level.
  - The connection is kept only for the same provider.
  - A plugin override clears the file's `effort`; without an override it stays.
- **`agents`, resume (rule 13).**
  - After the profile changes, a SendMessage resume runs with the new prompt and model.
  - The resume stores the new model and permission mode in the child session.
  - After the profile is removed, SendMessage returns Node's "profile is unavailable" text and starts no run.
- **`query`, `compact`, `context`, child compaction (rule 15).**
  - The run's `inject_agents_md` reaches its context requests and its compaction request; the summary run carries it.
  - A child's summary request with the flag off announces only the date; a desktop child's has no git status.

Desktop E2E: run each spec on both runtimes in the container runner.

- `subagents/conversation-session-subagent-catalog-refresh` (SHR04–SHR08): add, rename, disable and re-enable an agent in a running session.
- `subagents/conversation-session-subagent-runtime-refresh` (SHR01–SHR03): the current turn keeps its config and the next turn's spawn uses the new one.
- `subagents/conversation-session-built-in-subagent-model-overrides` (I20).
- `subagents/conversation-session-subagent-runtime-catalog-reasoning`.
- `plugins/runtime/plugin-subagent-override-cold` (plugin agent override).

A case that fails on Node too is not a parity gap.

The refresh specs (`subagent-refresh-capture.ts`, and the explicit tool lists in the model-override and reasoning specs) expect Node's child tool list, which includes `RespondToCoordinator`. zcode-rs has no such tool. That is a separate parity gap, outside this spec, so on Rust these specs run from a copy without that one tool name.

Results on Rust (2026-11-13). RespondToCoordinator is implemented on Rust (see "RespondToCoordinator" above); the refresh and override specs now run from their original tool lists, and the catalog-refresh `user` case fails on its tool list only when the tool is missing. The following failures are not gaps of this spec:

- `runtime-refresh` passes.
- `catalog-refresh` (2026-11-13): the `user` case passes. The `mcs` case fails afterwards, at the provider-prefix check (fixed on 2026-11-17, see below). When a request ends with a mid-conversation system message, Rust puts the message cache breakpoint on that system message. Node puts it on the latest non-system message (`finalizeLatestNonSystemMessageCacheControl`, core `runtime/helpers/provider-request-messages.ts`); the Rust counterpart is `query` `normalize.rs`. That is a request-shaping gap, outside this spec.
- `conversation-session-subagent-respond-to-coordinator` (2026-11-17, box): Node 3 passing, 4 failing (the four BG25 cases); Rust 1 passing, 6 failing. Rust also fails the two `MCS`/`non-MCS` render cases, which Node passes. Diagnosis (2026-11-17, box rerun, log `conversation-session_subagents_conversation-session-subagent-respond-to-coordinator.log`):
  - The first failing assertion is the parent's `subagent_reply` check (spec line 201, `peerEvidence`), not `coordinator_steer`. The `coordinator_steer` check at line 189 passes on Rust: the child's steer text is byte-identical to Node's template (`The coordinator sent a message while you were working:\n{body}\n\nAddress this before completing your current task.`, `prompts/agents/stranded_message.txt`, `kernel-api` `hooks.rs` `steer_text`).
  - The parent receives the RespondToCoordinator message as the raw `<subagent-message>` block. Node wraps it in its `subagent_reply` template (`Another ZCode session sent a message:\n{body}\n\n<permission guidance>`, `system-reminder/incoming-message.ts`), and the mid-turn form `subagent_reply_steer` when merged at a tool boundary.
  - Fix: `session` `lane.rs` `subagent_message_text`; `Waiting::text()` gives the steer form (wrapped in `<system-reminder>`), `turn_text()` the new-turn form. Red test first: `lane_order_tests` `a_subagent_message_keeps_its_arrival_place_and_source`, which failed on the raw block and passes now (session crate 398/398).
  - Later fixes in the same case: the subagent TaskOutput read (`agents` `task_output.rs` `agent_output`: the agent id is read as `local_agent` with its last report, `LiveAgent.result`); the TaskOutput display and the RespondToCoordinator display (`task_output_display`, `reply_display`, Node `result-display.ts`); and the cold read of a stored RespondToCoordinator reply (`protocol-zcode` `projection/cold.rs` `cold_display`), since the subagent transcript is loaded cold and a stored result keeps only its text.
  - Rust result (2026-11-17, after the cold fix): 4 passing, 3 failing. Passing: MCS render, non-MCS render, the combined case, and BG25 MCS tool (Node fails this one). Failing: BG25 MCS text, BG25 non-MCS tool, BG25 non-MCS text.
  - Node result (same spec, same code as origin/fork: the PR changes only `packages/rust-cli` and this spec, so the Node-side tree is identical): 3 passing (MCS render, non-MCS render, combined), 4 failing (the four BG25 cases) with `provider 未发出预期阶段 incoming-tool-compact-summary` / `incoming-text-compact-summary`. The BG25 failures are pre-existing on the Node side (test or fixture stage), not a Rust gap. Not investigated further.
  - A tab crash (`WebDriverError: tab crashed`) appeared once in the `afterEach` of an earlier Rust run and did not recur in the last run.
- Rust `catalog-refresh` (2026-11-17, box): passes, both `user` and `mcs` cases. The `mcs` case needed the cache breakpoint fix (`query` `normalize.rs`) and the RespondToCoordinator entry in the child tool list in Node order (after the restored search tools).
- `plugin-subagent-override-cold`: PASS on Rust and PASS on Node (2026-11-17, box). It used to fail on Rust: zcode-rs skipped the `documents` plugin, whose MCP server runs in the Node CLI plugin host (`ext` `plugins/select.rs`, `NodeDependency::PluginHost`). The helper-hosted admission in `select.rs` (`node_helper`, `served`) now loads it; only a plugin whose server has an `auth` block stays out (`OfficialAuth`). No change was needed for this spec.
- `built-in-subagent-model-overrides` (an E2E helper import is missing), `runtime-catalog-reasoning` (the custom form overflows horizontally) and `subagent-coding-plan-login-catalog-stale` (the OAuth URL is not captured) fail on Node too.

Results of the four task-5 specs (2026-11-17, box; Rust / Node):

- `subagent-catalog-refresh`: PASS / PASS.
- `subagent-runtime-refresh`: PASS / FAIL. Node failed twice (two box runs, logs `pr516-task5-node` and `pr516-task5-node2`) at `conversation-session-subagent-runtime-refresh.test.ts:129`, `expect(compacts.length).toBeGreaterThan(0)`: no request matched the `shr-compact` fixture on Node, so no post-compaction trajectory was exported. Rust reaches that compaction and passes. Recorded as a Node-side divergence in the spec; not a Rust gap, and not investigated further.
- `built-in-subagent-model-overrides`: FAIL / FAIL, both with `Cannot find module '@/request-security-edition/messages.js'` in the test setup. Pre-existing, same on both runtimes.
- `runtime-catalog-reasoning`: FAIL / FAIL, both at `I68` (`catalog-reasoning.test.ts:130/256/293/669/702`). Pre-existing, same on both runtimes.
