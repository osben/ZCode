# Rust agent: default Flash model for built-in subagents (upstream 4.1.2)

Status: implemented in zcode-rs (`packages/rust-cli`). Extends `specs/fork-rust-subagent-runtime-config.md` (rules 7 and 9).

## Background

Upstream CLI 4.1.2 (`raw/b-glm/zcode.cjs`, no source) gives a built-in subagent a cheaper model by default. The evidence in the bundle:

- `resolveSubagentSelection` (minified `bci`) takes `profileSelection`, `overrideSelection`, `applyDefaultModelRule`, `resolveSelection` and `parentSelection`. When there is no profile selection and no override selection and `applyDefaultModelRule` is true, it calls `resolveSubagentDefaultFlashSelection` (`Agc`). A result that resolves without a `selectionIssue` is the child's selection; otherwise the parent's selection applies as before.
- `resolveSubagentDefaultFlashSelection`: the parent provider must be one of `Kd.zaiIndividualCodingPlan`, `Kd.zaiTeamCodingPlan`, `Kd.bigmodelIndividualCodingPlan`, `Kd.bigmodelTeamCodingPlan`, and the parent model (after `normalizeOfficialGlmModelId`) one of `GLM-5.4`, `GLM-5.3`. The result is the same provider with model `GLM-5.3-Flash`. The provider ids are `account:zai-individual-coding-plan`, `account:zai-team-coding-plan`, `account:bigmodel-individual-coding-plan`, `account:bigmodel-team-coding-plan`.
- The call site (`runExploreAgent`, which every subagent run goes through) passes `applyDefaultModelRule: profile.source === "built-in" && profile.inheritParentModel !== true` and `resolveSelection: resolveEffectiveModelSelection`, with `completeMissingReasoningLevel: true` for the Flash selection.
- `inheritParentModel` comes from the list `builtInModelInheritParent` (`parseBuiltInModelInheritParent`, values `general-purpose` and `Explore`): `JIe` sets it on the built-in profile named in the list. The Host's state loader drops a list entry whose agent has a model override (`z5c`). The runtime key is `subagents.builtInModelInheritParent`; the Host's `subagents/readRuntimeConfig` reply carries `builtInModelInheritParent` only when the list is not empty (`VPs`).
- `builtInModelDefaultsRevision` (`iat = 1`): `importSubagentStateSelections` resets `builtInModelSelectionOverrides` to `{}` once when the stored revision is below 1, and stores revision 1.
- `GLM-5.4` is the first entry of the official GLM id list (`nEr`, `normalizeOfficialGlmModelId`). The 4.1.2 bundles ship no builtin provider catalog file, so the catalog still comes from the server.

## Owners

| State                                                       | Owner                                           | Writers                   |
| ----------------------------------------------------------- | ----------------------------------------------- | ------------------------- |
| `builtInModelInheritParent`, `builtInModelDefaultsRevision` | Host (Settings, `agents-state.json`)            | Settings UI only          |
| The agent's `inherit_parent_model` flag                     | `agents` `AgentCatalog::prepared_definitions`   | derived from the snapshot |
| The child's selection                                       | `agents` `spawn` (start and SendMessage resume) | derived per start         |

Rust never writes Host state. The revision reset is a Host rule (the Rust agent only reads the overrides the Host already resolved), so nothing in Rust implements it.

## Product rules

1. **Snapshot.** The `ready` reply of `subagents/readRuntimeConfig` may carry `builtInModelInheritParent`, an array of `general-purpose` / `Explore`. It is optional in the generated `inbound.json`: the shared zod schema (`subagentRuntimeConfigSchema`) is upstream-identical and is not edited, so `scripts/fork-rust-agent/inbound-schema.mts` extends its `ready` shape with the key. So a Host that omits it (the fork Node host today) and one that sends it are both accepted. A value outside the two names fails the reply, as the zod enum does.
2. **Flag.** Each listed built-in agent gets `inherit_parent_model: true`. A user, project, plugin or Host profile never gets it. A listed agent that also has a Settings override keeps the override (the override wins, rule 4).
3. **Default rule.** A child gets the same provider with model `GLM-5.3-Flash` when all of these hold:
   - the agent is the built-in `Explore` or `general-purpose` (source built-in; the TUI's `Plan` and `fork` are not covered);
   - it has no full selection (no Settings override, no profile) and `inherit_parent_model` is false;
   - the parent selection's provider is one of the four coding-plan account providers above and its model equals `GLM-5.4` or `GLM-5.3`, compared without case;
   - the model catalog has an entry for that provider and `GLM-5.3-Flash`.
     Otherwise the child follows the parent, as before. The `model` field of a built-in (`inherit` for `Explore`) is Rust's own marker and plays no part.
4. **Precedence.** A full selection (Settings override or profile) wins over the rule. The inherit list wins over the rule. The Agent tool's `effort` input still replaces the reasoning level of whichever selection applies.
5. **Reasoning level.** The Flash selection takes the catalog entry's default level (`CatalogModel::default_level`: the configured default, else the last level), as Node's `completeMissingReasoningLevel`. The account connection follows the parent (same provider).
6. **Where it applies.** At every child start (the Agent tool) and at a SendMessage resume that re-resolves the definition, from the parent run's current selection. Without a model catalog (no directory registered) the rule does not apply. It applies on the desktop, the TUI and headless runs alike, as in the upstream CLI.
7. **Off-peak.** Inside an off-peak run the run's model overrides the child's selection at each start (`OffPeakPort::child_binding`), which is Node's `overrideSelection`, so the rule has no effect there.
8. **Not validated.** The Flash selection is built from a catalog entry, so the desktop up-front check (rule 9 of the runtime config spec) is not needed for it.

## Divergence

- The fork Node CLI (`apps/zcode-cli`) and the fork Node host (`packages/services`) do not have the default rule, the `builtInModelInheritParent` setting or the revision reset yet. They arrive with the upstream source merge. Until then the Node desktop Agent follows the parent while zcode-rs (desktop, TUI, headless) picks Flash for a coding-plan parent on GLM-5.4 or GLM-5.3. The fork Node host never sends `builtInModelInheritParent`, so a user cannot opt out on the fork desktop until the merge.
- `GLM-5.4` is not added to the Node canonical id list (`packages/shared/src/official-glm-model-id.ts`): that file is upstream-identical and arrives with the source merge. Rust has no such list; the rule compares the parent model with `GLM-5.4` and `GLM-5.3` without case (`base::models`). The Rust bundled `zcode-builtin.json` stays byte-equal to `config/provider/zcode-builtin.json` and gets no GLM-5.4 entry: upstream 4.1.2 ships none.

## Acceptance scenarios

Fork Rust tests in `crates/agents` (`default_model_tests.rs`) and `crates/protocol-zcode` (`subagent_config_tests.rs`):

- a coding-plan parent on GLM-5.4 gives Flash to `Explore` and to `general-purpose` (and on GLM-5.3, and with a differently cased model id);
- a non-coding-plan provider, or a coding-plan parent on another model, follows the parent;
- a Settings override wins; the inherit list wins; a plugin or user profile is untouched;
- a catalog without the Flash model, or without a catalog, follows the parent;
- the snapshot parser reads the list and the schema accepts the key.
