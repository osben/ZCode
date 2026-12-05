//! W9b-2 (9.57, divergence 830): the presentation catalog's slash commands. Node's `listAppProtocolBuiltinSlashCommands`
//! (`packages/bootstrap/src/zcode-protocol/slash-commands.ts`) puts the built-ins before the custom commands, so the `/` panel
//! and the `+` menu show `goal` and `workflow` (the desktop barrier of the workflow E2E). Rust lists the built-ins it runs.
//! `workflow` is listed only while the gate is open (DWG-03). A custom command or skill with a reserved name is dropped
//! (Node's reserved filter), except the runtime's own built-in skills (`init`, `loop`, `security-review`), which Rust runs.
//! The reserved set itself lives in `rust_cli_kernel_api::slash_names`, shared with the expansion.

use rust_cli_kernel_api::slash_names::offered;
use serde_json::{Value, json};

#[cfg(test)]
#[path = "slash_builtins_tests.rs"]
mod tests;

/// `(name, summary, usage)`, the text of `packages/shared/src/zcode-slash-command-help.ts`, in Node's order
/// (`APP_PROTOCOL_VISIBLE_BUILTIN_SLASH_COMMAND_NAMES`: goal, workflow, compact, init, dream). This table holds the three
/// built-in commands Rust runs itself before `init`. `init` is not here: Rust runs `/init` as its built-in skill, and that skill
/// reaches the catalog through the custom-command list with its built-in flag. `dream` follows it ([`DREAM`]).
const BUILTINS: [(&str, &str, &str); 3] = [
    (
        "goal",
        "Show or set the current session goal.",
        "/goal [pause|resume|clear|replace <objective>|<objective>]",
    ),
    (
        "workflow",
        "Design and launch a dynamic workflow for a task.",
        "/workflow [what the workflow should accomplish]",
    ),
    (
        "compact",
        "Compact the current conversation with optional instructions.",
        "/compact [instructions]",
    ),
];

/// Fork (project memory, slice 5): the manual `/dream`, last of Node's five (`zcode-slash-command-help.ts`). Listed whether or not
/// memory is on, as Node lists it: a session without memory answers it with the skip sentence.
const DREAM: (&str, &str, &str) = ("dream", "Consolidate project memory now.", "/dream");

/// The catalog: the built-ins (`workflow` only while `workflow_enabled`), then the custom entries. Each custom entry is a
/// catalog object with a `name`, and a flag that is true for the runtime's own built-in skill. A reserved name is dropped
/// unless its entry is a built-in skill.
pub(crate) fn catalog_commands(
    workflow_enabled: bool,
    custom: impl IntoIterator<Item = (Value, bool)>,
) -> Vec<Value> {
    let builtin_entry = |(name, summary, usage): &(&str, &str, &str)| json!({"name": name, "description": summary, "inputHint": usage, "source": "builtin"});
    let mut commands: Vec<Value> = BUILTINS
        .iter()
        .filter(|(name, _, _)| *name != "workflow" || workflow_enabled)
        .map(builtin_entry)
        .collect();
    let first_custom = commands.len();
    commands.extend(
        custom
            .into_iter()
            .filter(|(command, builtin)| {
                command["name"]
                    .as_str()
                    .is_none_or(|name| offered(name, *builtin))
            })
            .map(|(command, _)| command),
    );
    // Node's order ends goal, workflow, compact, init, dream: `dream` follows the runtime's `init` skill when the custom list
    // has it, else it follows `compact`.
    let after_init = commands[first_custom..]
        .iter()
        .position(|command| command["name"] == "init")
        .map(|at| first_custom + at + 1);
    commands.insert(after_init.unwrap_or(first_custom), builtin_entry(&DREAM));
    commands
}
