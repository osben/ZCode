# zcode-rs: the four remaining system prompt keys as Node sends them

Status: user decision 2026-11-30 (same scope as Communication). Applies to the desktop app-server only
(`spec.node_desktop`). The TUI and `-p` keep the lean Rust text and read no override file.

Keys: `cli-prefix`, `identity-intro`, `harness`, `context-management`. The fifth key of the same family,
`communication`, is in [fork-rust-communication-prompt.md](fork-rust-communication-prompt.md); the three memory keys are in
[fork-rust-project-memory.md](fork-rust-project-memory.md). This spec closes the last open row of
[fork-node-agent-removal.md](fork-node-agent-removal.md).

Node's own code is the source of truth:

- `packages/shared/src/system-prompt.ts`: `DEFAULT_CLI_PREFIX_PROMPT`, `DEFAULT_IDENTITY_INTRO_PROMPT`,
  `OUTPUT_STYLE_IDENTITY_INTRO_PROMPT`, `DEFAULT_HARNESS_PROMPT`, `DEFAULT_CONFIRMATION_PARAGRAPH`,
  `DEFAULT_CONTEXT_MANAGEMENT_PROMPT`.
- `apps/zcode-cli/packages/core/src/context/sections/cli-prefix.ts`, `sections/identity.ts`: `buildCliPrefixSection`,
  `buildIdentitySection`, `buildHarnessBlock`.
- `apps/zcode-cli/packages/core/src/context/dynamic-sections.ts`: `buildContextManagementSection`.
- `apps/zcode-cli/packages/core/src/context/builder.ts`: order, incognito toggles, `--system-prompt`, system message split.
- `apps/zcode-cli/packages/core/src/runtime/methods/context.ts`: `resolveMainAgentSystemPromptOverrides` (main runtimes only).
- `apps/zcode-cli/packages/core/src/subagent/context-builder.ts`: a child gets the default cli prefix, never an override.
- `apps/zcode-cli/packages/bootstrap/src/system-prompt.ts`: the file loader.

## 1. What changes

Before, the desktop app-server sent zcode-rs's own wording for these parts and read none of the four files:

| Part                       | Rust before                                                                    | Node                                                                                       |
| -------------------------- | ------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------ |
| first system block         | `You are ZCode, an interactive coding agent.` (final period)                   | `You are ZCode, an interactive coding agent` (no period)                                   |
| intro sentence             | `You are an interactive agent that ...` (no "ZCode"), own output style wording | `You are an interactive ZCode agent that ...`, `OUTPUT_STYLE_IDENTITY_INTRO_PROMPT`        |
| `# Harness` bullets        | indented with one space (`" - "`), rendered from the lean body                 | `- ` bullets, `DEFAULT_HARNESS_PROMPT`, the reminder variant for a model without MCS turns |
| confirm-first, harness off | a `Caution` session section                                                    | the last paragraph of the identity (static) block                                          |
| `# Context management`     | two sections (`Context management`, `Working style`)                           | one section, one key                                                                       |

After, on the desktop app-server, the first block, the static block (identity) and the context management text are Node's,
byte for byte, or the user's override in their place.

## 2. Rules

K1. **Owner of the choice.** `ContextConfig::communication` (`CommunicationPrompt::Node`) is the one owner, now for all five
prompt keys of the desktop. It is set from `options::communication_prompt(spec.node_desktop)`. Nothing else reads
`node_desktop` for these parts. `CommunicationPrompt::Lean` (TUI, `-p`) uses the old texts and never asks the port.

K2. **Texts.** `prompts/system/cli_prefix.txt`, `identity_intro.txt`, `identity_intro_output_style.txt`,
`harness_block_reminders.txt` are written by `scripts/rust-cli/system-prompt-keys-goldens.ts` from the imported Node
constants. `harness_block.txt` (already Node's `DEFAULT_HARNESS_PROMPT`, used by the workflow actor) and `security.txt`
are checked by the same script against Node and rewritten from it. The lean TUI files (`identity.txt`, `intro.txt`,
`intro_output_style.txt`, `lean_body.txt`) stay as they are. `crates/context/tests/golden/system-prompt-keys.json` holds
Node's rendered result for the default and for each override case; the Rust tests compare their own render with it, so a
change of a Node constant or builder fails the Rust test until the script runs again.

K3. **Override files.** `<home>/.zcode/system-prompt/<key>.md`, home as for the other keys (`HOME`, `USERPROFILE`, the OS
home). Text left after JavaScript `trim()` wins. A missing, empty or blank file keeps the default. Any other read failure
is logged and keeps the default. All five files (`communication` included) are read together on the first request of a
session that asks, kept until the session closes (`PromptOverrides::overrides`, `forget`). A changed file does not
reach a running session.

K4. **Which requests.** Overrides apply to main requests only: the main loop and its compaction (`is_main_request`). A side
request that the assembler builds the default text for gets the defaults, never the files. A subagent child does not use
the assembler's system blocks: it sends Node's default cli prefix (no period, never the override) from
`crates/agents/src/report.rs`. A workflow actor has its own identity text and takes no override.

K5. **Incognito.** `systemPromptOverrides` off: every override is ignored and the port is not asked. `identity` off: no
first block (so no `cli-prefix`), no intro sentence (so no `identity-intro`); the security notice starts the static block.
`harness` off: the `# Harness` block and its override are gone and the confirm-first paragraph
(`DEFAULT_CONFIRMATION_PARAGRAPH`, `communication_confirmation.txt`) takes its place in the static block, as Node's
`buildIdentityPrompt` does; no `Caution` session section is sent on the desktop any more. `context-management` is not
gated by `identity` or `harness` (Node keeps the section with them off).

K6. **First block.** One system block with the override text (or Node's default), no `cache_control`. It is still sent with
`--system-prompt` (Node builds it before the custom body) and honours the override there. It is skipped for incognito
`identity` off.

K7. **Static block.** Node's identity section for a main desktop session:
`"\n" + intro + "\n\n" + security + "\n\n" + harness`.
`intro` is the `identity-intro` override, else the Output Style intro when a style is active (`outputStyle` not excluded),
else the default. `harness` is the `harness` override verbatim, else `DEFAULT_HARNESS_PROMPT`, whose delivery sentence is
replaced by the reminder sentence for a model without mid-conversation system turns. Without `identity` the block starts
with the security notice (no leading newline). `--system-prompt` skips this block.

K8. **Cache scope.** The default static block stays `{ephemeral, scope: global}` (the same for every session). A session
whose rendered static block uses an `identity-intro` or a `harness` override is session specific, so its block is
`{ephemeral}` without scope (Node never marks a scope). An override that is not rendered (incognito `identity` or
`harness` off, side request) does not change the scope.
For an Anthropic-compatible custom gateway, the provider adapter removes unsupported `scope` fields but preserves the
three Node block boundaries and their existing cache controls: the CLI prefix remains uncached, while the static and
session blocks remain separate `{ephemeral}` blocks. It must not merge the static and session text or move a cache
breakpoint onto the CLI prefix.

K9. **Context management.** Default: unchanged bytes, `context_management.txt` + `act_dont_rederive.txt` joined by one blank
line equal `DEFAULT_CONTEXT_MANAGEMENT_PROMPT` (the script asserts it). With an override: one session section
`Context management` holds the override text, and `Working style` is not sent (Node replaces the whole body, the
act-don't-rederive paragraph included). Position as before. With `--system-prompt` neither is sent.

K10. **`/context`.** The static block is the `Core instructions` row, the session sections keep Rust's names
(`Context management`, `Working style`; with an override only the first). Node names them `Agent Identity`,
`Context Management`; kept, as in the Communication spec C9.

K11. **Plain CLI runs.** `CommunicationPrompt::Lean` renders the old first block (with period), the old static block and the
two context management sections. No override file is read, even if present.

## 3. Acceptance cases

1. The four generated texts equal the golden constants; `security.txt` and `harness_block.txt` equal Node's.
2. Desktop, no override, harness on, MCS model: the system blocks are `[Node cli prefix, Node identity section (global scope),
session block]`; the identity section equals the golden `default`.
3. A model without MCS turns: the identity section equals the golden `reminders` case.
4. An active output style: the intro is Node's output style intro; with an `identity-intro` override, the override wins.
5. Override cases (plain, padded, multi line, blank, empty) for each key equal the Node builder's result; blank and empty
   fall back to the default.
6. `identity-intro` or `harness` override: the static block has no cache scope; `cli-prefix` or `context-management`
   override alone keeps the global scope.
7. Incognito: `systemPromptOverrides` off gives defaults and no port ask; `identity` off drops the first block and the
   intro; `harness` off drops the `# Harness` block and its override and puts the confirm-first paragraph in the static
   block, once, with no `Caution` section.
8. `--system-prompt`: first block still sent (override honoured); static block and context management are not.
9. A side request and a subagent child get the defaults; the child's first block is Node's default without period.
10. The files are read once per session; a closed session reads again.
11. TUI and `-p`: unchanged text, no read.
12. `context-management` override: one `Context management` section, no `Working style`.
13. A custom Anthropic-compatible gateway sends the same three system texts as Node, in the same order; only unsupported
    cache-control scope metadata is removed.

## 4. Known differences

- Node's dynamic block starts with `"\n\n"`; Rust's does not (Communication spec 4.2). Node's `Agent Identity`, `Dynamic
Behavior` and `Context Management` section names in `/context` stay Rust's names.
- Side requests that Node builds with their own prompts (title, goal verification, hook prompts) keep zcode-rs's identity
  block with the final period. Node does not send the cli prefix there at all. Existing difference, not widened.
- The first block of the `--system-prompt` path keeps `cache_control: {ephemeral}` (Rust), where Node sends none.
- Node reads the files at app creation for the whole process; Rust freezes per session, like the Communication key.
