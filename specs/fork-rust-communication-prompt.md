# zcode-rs: the Communication section as Node sends it

Status: user decision 2026-11-29. Applies to the desktop app-server only (`spec.node_desktop`). The TUI and `-p` keep
the short Rust text (see "Open question: the TUI and `-p`").

Node's own code is the source of truth:

- `packages/shared/src/system-prompt.ts`: `DEFAULT_COMMUNICATION_PROMPT`, `DEFAULT_CONFIRMATION_PARAGRAPH`,
  `SYSTEM_PROMPT_OVERRIDE_KEYS`.
- `apps/zcode-cli/packages/core/src/context/dynamic-sections.ts`: `buildDynamicBehaviorSection`.
- `apps/zcode-cli/packages/core/src/context/builder.ts`: where the section sits, which sessions get it.
- `apps/zcode-cli/packages/core/src/runtime/methods/context.ts`: `resolveMainAgentSystemPromptOverrides`.
- `apps/zcode-cli/packages/bootstrap/src/system-prompt.ts` and `app/create-app.ts`: where the override files are read.

## 1. What changes

Before, on every surface, zcode-rs sent three short sections where Node sends one long one:

| Section       | Rust before (about 1 KB in all)                  | Node                                                                           |
| ------------- | ------------------------------------------------ | ------------------------------------------------------------------------------ |
| Communication | one sentence about matching the surrounding code | `# Communicating with the user`, about 3.4 KB (`DEFAULT_COMMUNICATION_PROMPT`) |
| Pronouns      | the they/them paragraph                          | a paragraph inside the same constant                                           |
| Caution       | an older wording of the confirm-first paragraph  | the last paragraph of the same constant                                        |

After, on the desktop app-server, the model gets Node's constant in one section, byte for byte, or the user's
`communication` override in its place. The TUI and `-p` are unchanged.

Rust never read a `communication` override. The Host does not send override texts either: the `systemPromptOverrides`
field of the protocol is the incognito boolean. Node's only channel is the file `~/.zcode/system-prompt/communication.md`,
read once when a session runtime is created, and Rust now reads the same file.

## 2. Rules

C1. **Owner of the choice.** `ContextConfig::communication` (`CommunicationPrompt::Lean` or `Node`) is the one owner. The
assembler sets it from `options::communication_prompt(spec.node_desktop)`, the same pattern as
`options::instruction_lookup`. Nothing else reads `node_desktop` for this.

C2. **Text.** `packages/rust-cli/prompts/system/communication.txt` is written by
`scripts/rust-cli/communication-prompt-goldens.ts` from the imported `DEFAULT_COMMUNICATION_PROMPT`, never typed by hand.
A test compares it with the golden `crates/context/tests/golden/communication-prompt.json`, which the same script writes,
so a change of the Node constant fails the Rust test until the script runs again.

C3. **Shape with the Node option, harness on.** One session section named `Communication` holds the text. There is no
`Pronouns` section and no `Caution` section: both paragraphs are already inside Node's text, and sending them again would
double them. With a `communication` override, the override is the whole section (Node replaces guidance, code-style rule,
pronouns and the confirm-first paragraph together).

C4. **Incognito.** `harness` off drops the Communication section, as before. The confirm-first paragraph stays as the
floor (`Caution` section, Node `identity.ts`). On the desktop its text is Node's `DEFAULT_CONFIRMATION_PARAGRAPH` byte for
byte (`prompts/system/communication_confirmation.txt`, written by the same script), not zcode-rs's own wording, which is
an older variant that differs from it after "look at the target". `systemPromptOverrides` off ignores
the override file, so the default text is sent.

C5. **Override.** The file is `<home>/.zcode/system-prompt/communication.md`, home as for the memory keys
(`HOME`, then `USERPROFILE`, then the OS home). A present file with text left after JavaScript `trim()` wins. A missing,
empty or blank file keeps the default. Any other read failure is logged and keeps the default. The value is frozen per
session on the first request that asks (Node reads at runtime creation) and dropped when the session closes.

C6. **Which requests.** The override applies to main requests only (the session's main loop and its compaction), like
Node's `resolveMainAgentSystemPromptOverrides`. A request of another source that the assembler builds the default system text for (a
side request) gets the default Node text. A subagent child does not use these sections at all (`SubagentContext` replaces the system blocks, see the
subagent rows of [fork-rust-agent-parity.md](fork-rust-agent-parity.md)).

C7. **`--system-prompt`.** A custom system prompt replaces all default sections, so there is no Communication section and
no override read, as before.

C8. **Position.** The section is the first session section, directly after the static block and before Session guidance,
Memory, Context management. Node's order is the same where Rust has the section: Dynamic Behavior, Session guidance,
Memory, Context management. Sections are joined by one blank line on both sides (Node `buildSectionContent` joins with
`"\n\n"`). Node's Desktop Context section sits in front of it in Node, but Rust sends that text in the environment
announcement ([fork-rust-desktop-context-announcement.md](fork-rust-desktop-context-announcement.md)).

C9. **`/context`.** The desktop lists one `Communication` row instead of three (`Communication`, `Pronouns`, `Caution`).
Node's name for the section is `Dynamic Behavior`. Rust keeps its own fixed section names
(`kernel-api` `context_usage.rs`, `PromptSectionUsage`), which the desktop does not show: Rust system sections
reach the Host as one `system_prompt` category ([fork-rust-context-breakdown.md](fork-rust-context-breakdown.md)).

## 3. Acceptance cases

1. `communication.txt` equals the golden `default`, which is `buildDynamicBehaviorSection().content`.
2. Desktop, harness on, no override: the session text contains Node's text once, the section list is
   `Core instructions, Communication, Session guidance, Memory, Context management, Working style, ...`, and neither the
   pronoun paragraph nor the confirm-first paragraph appears outside the Node text.
3. Desktop with an override: the section is the golden override result (trimmed text), and Node's default is absent.
   Whitespace padding is trimmed, blank and empty files fall back to the default (golden cases).
4. Desktop, incognito without `systemPromptOverrides`: the default text, the file ignored.
5. Desktop, incognito without `harness`: no Communication section, Node's confirm-first paragraph present once.
6. A side request gets the default text, never the override.
7. The override is read once per session: a changed file does not affect a running session; a new session sees it.
8. TUI and `-p` (`CommunicationPrompt::Lean`): the three short sections, unchanged, and no override file is read.
9. `options::communication_prompt(true)` is `Node`, `(false)` is `Lean`.
10. The override reader trims like JavaScript (`\u{FEFF}` is whitespace), reads only the whitelisted key it is asked for.

## 4. Known differences

### 4.1 Other override keys

Node's whitelist has eight keys. Rust reads three (the memory keys, [fork-rust-project-memory.md](fork-rust-project-memory.md))
and now `communication`. The other four are not read. A file for one of them changes nothing on Rust.

| Key                                                    | Node                                                                       | Rust today                                                               | What a port takes                                                                                                                                                        |
| ------------------------------------------------------ | -------------------------------------------------------------------------- | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `cli-prefix`                                           | the first system message, `DEFAULT_CLI_PREFIX_PROMPT`                      | the identity block (`texts::identity()`, with a final period), not read  | read the file through the same per-session port, pass it into `system_blocks` as the identity text. Small. Also settle the period (Node's constant has none).            |
| `identity-intro`                                       | the intro sentence of the identity section                                 | the `intro` text inside the static block `lean_body`, not read           | the static block is `scope: global` and shared by every session. An override makes it per session, so the cache scope must drop to ephemeral for those sessions. Medium. |
| `harness`                                              | the `# Harness` block of the identity section                              | the harness part of `lean_body`, spliced by the model's reminder wording | same cache change as `identity-intro`, and the override has to replace the reminder variants that `lean_body` renders. Medium.                                           |
| `context-management`                                   | the whole `# Context management` body, the act-dont-rederive part included | two sections, `Context management` and `Working style`, not read         | with an override emit one section with the override text and skip `Working style`. Small, but `/context` shows one row less.                                             |
| `memory-guidance`, `memory-extraction`, `memory-dream` | as above                                                                   | done ([fork-rust-project-memory.md](fork-rust-project-memory.md))        | none                                                                                                                                                                     |

Node also gives its subagent and workflow children the code defaults, never the overrides. Rust does the same for the keys
it reads.

### 4.2 Leading separator

Node sends its whole dynamic system block with a leading `"\n\n"` (`builder.ts`, `assembleSystemMessages`). Rust sends
the session block without it. This is a property of the whole block, not of Communication, and it is the same for the
Memory and Context management text that already matches Node. It stays a difference. Cost to port: one prefix on the
desktop session block, which changes the bytes of every desktop session block and its tests.

### 4.3 Names and count in `/context`

See C9. Kept on purpose, as for `Finishing work` and `Memory notes`.

### 4.4 Other requests

A side request that the assembler builds the default system text for gets Node's text on the desktop, as it got the Rust
text before. Node's side requests build their own prompts. This is an existing difference of those requests, not widened here.

## 5. Open question: the TUI and `-p`

Node's CLI builds its prompt with the same core `ContextBuilder`, so Node's own CLI sends this same constant
(and honours the same override file). The TUI and `-p` keep the short Rust text here because the request was limited to
the desktop app-server. Moving them is one config value (`CommunicationPrompt::Node` for every surface) plus the
override port, and it would change every TUI prompt. It needs a decision.
