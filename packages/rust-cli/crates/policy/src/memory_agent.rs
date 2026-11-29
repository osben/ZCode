//! Fork (specs/fork-rust-project-memory.md, slice 4): the tool policy of the memory agent (extraction and, later, Dream).
//!
//! Node `evaluateMemoryAgentToolPolicy` (`core/src/memory/memory-agent-loop.ts`). The agent runs in yolo mode with a broker that
//! denies every question, so this check, made per call before anything runs, is the only gate: `Read`, `Grep` and `Glob`; `Write` and
//! `Edit` of a `.md` file inside the memory root without a sensitive segment; `Bash` for a read-only command or one non-recursive
//! `rm` of absolute `.md` paths inside the root. The deny texts go back to the model as tool results, so they are Node's bytes.
//!
//! Not ported: Node's cmd.exe read-only rules (`isCmdShellReadOnlyCommand`). A Windows build denies every `Bash` call of the
//! memory agent, which only narrows what the agent may do.

use rust_cli_kernel_api::env_files::PathStyle;
use serde_json::Value;

use crate::memory_file::{contained_relative, has_sensitive_segment};
use crate::shell::parse::{analyze, is_permission_safe};

/// What the memory agent may do with one call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// The text of the tool result the model gets instead.
    Denied(String),
}

/// Where the call's paths resolve and which directory is the memory root.
#[derive(Clone, Copy, Debug)]
pub struct AgentScope<'a> {
    pub root: &'a str,
    pub working_directory: &'a str,
}

const JOURNAL_SEGMENT: &str = ".fork_dream-journal";

/// Node `evaluateMemoryAgentToolPolicy`. `known` is whether the call's tool is in the catalog the request carried; the catalog
/// miss is answered before anything else, with the text the loop's own "no such tool" gives.
pub fn evaluate_agent_call(
    name: &str,
    input: &Value,
    known: bool,
    scope: &AgentScope<'_>,
) -> Verdict {
    if !known {
        return Verdict::Denied(format!(
            "<tool_use_error>Error: No such tool available: {name}</tool_use_error>"
        ));
    }
    if name == "Agent" || name.starts_with("mcp__") {
        return deny_tool(scope.root);
    }
    match name {
        "Write" | "Edit" => {
            if contained_markdown_mutation(input, scope) {
                Verdict::Allowed
            } else {
                deny_tool(scope.root)
            }
        }
        "Bash" => {
            let command = string_property(input, "command").filter(|command| !command.is_empty());
            match command {
                Some(command)
                    if read_only_command(command) || contained_markdown_removal(command, scope) =>
                {
                    Verdict::Allowed
                }
                _ => Verdict::Denied(format!(
                    "Only read-only shell commands and rm with all paths inside {} are permitted in this context (ls, find, grep, cat, stat, wc, head, tail, and similar)",
                    scope.root
                )),
            }
        }
        "Read" | "Grep" | "Glob" => Verdict::Allowed,
        _ => deny_tool(scope.root),
    }
}

fn deny_tool(root: &str) -> Verdict {
    Verdict::Denied(format!(
        "only Read, Grep, Glob, read-only Bash, and Edit/Write within {root} are allowed"
    ))
}

fn style() -> PathStyle {
    if cfg!(windows) {
        PathStyle::Windows
    } else {
        PathStyle::Posix
    }
}

fn string_property<'a>(input: &'a Value, property: &str) -> Option<&'a str> {
    input.get(property)?.as_str()
}

/// Node `resolveWorkspacePath`: an absolute path is normalized, a relative one resolves against the working directory.
fn resolve(path: &str, scope: &AgentScope<'_>) -> String {
    let style = style();
    if style.is_absolute(path) {
        style.normalize(path)
    } else {
        style.normalize(&style.join(scope.working_directory, &[path]))
    }
}

fn contained_markdown_mutation(input: &Value, scope: &AgentScope<'_>) -> bool {
    let Some(path) = string_property(input, "file_path").filter(|path| path.ends_with(".md"))
    else {
        return false;
    };
    contained_relative(style(), scope.root, &resolve(path, scope))
        .is_some_and(|relative| !has_sensitive_segment(&relative))
}

/// A read-only command. The git check is the strict one (Node treats git as read-only only when the working directory's git
/// configuration is trusted, which the extraction prompt never needs).
fn read_only_command(command: &str) -> bool {
    !cfg!(windows) && crate::is_read_only(command, true)
}

/// One `rm` of absolute `.md` paths inside the root, without a recursive option, glob, redirect or variable prefix. The Dream
/// journal is the runtime's own and is never removed; a sensitive segment is not checked (as Node).
fn contained_markdown_removal(command: &str, scope: &AgentScope<'_>) -> bool {
    if cfg!(windows) {
        return false;
    }
    let analysis = analyze(command);
    if !is_permission_safe(&analysis) || analysis.commands.len() != 1 {
        return false;
    }
    let invocation = &analysis.commands[0];
    if invocation.argv.first().map(String::as_str) != Some("rm") {
        return false;
    }
    if !invocation.redirects.is_empty() || !invocation.env_assignments.is_empty() {
        return false;
    }
    let style = style();
    let mut after_options = false;
    let mut paths = 0;
    for argument in &invocation.argv[1..] {
        if !after_options {
            if argument == "--" {
                after_options = true;
                continue;
            }
            if argument.starts_with('-') {
                if argument == "--recursive" || is_recursive_short(argument) {
                    return false;
                }
                continue;
            }
        }
        if argument.contains(['*', '?', '[']) {
            return false;
        }
        if !style.is_absolute(argument) || !argument.ends_with(".md") {
            return false;
        }
        let Some(relative) = contained_relative(style, scope.root, &style.normalize(argument))
        else {
            return false;
        };
        let first = relative.split(['/', '\\']).next().unwrap_or_default();
        if first.to_lowercase() == JOURNAL_SEGMENT {
            return false;
        }
        paths += 1;
    }
    paths > 0
}

/// `/^-[a-zA-Z]*[rR]/`: a short option group that holds an r or R.
fn is_recursive_short(argument: &str) -> bool {
    let Some(rest) = argument.strip_prefix('-') else {
        return false;
    };
    for c in rest.chars() {
        if c == 'r' || c == 'R' {
            return true;
        }
        if !c.is_ascii_alphabetic() {
            return false;
        }
    }
    false
}

/// Node `collectDreamTouchedPaths` for one call: the `.md` files inside the memory root a `Write`, an `Edit` or an `rm` names, in
/// first-seen order, resolved against the working directory. The caller keeps the set and its order across calls.
pub fn dream_touched_paths(name: &str, input: &Value, scope: &AgentScope<'_>) -> Vec<String> {
    let mut found = Vec::new();
    match name {
        "Write" | "Edit" => {
            let path = string_property(input, "file_path").filter(|path| !path.is_empty());
            found.extend(path.and_then(|path| touched_markdown(path, scope)));
        }
        "Bash" => {
            let command = string_property(input, "command").filter(|command| !command.is_empty());
            for invocation in command
                .map(analyze)
                .iter()
                .flat_map(|analysis| &analysis.commands)
            {
                if invocation.argv.first().map(String::as_str) != Some("rm") {
                    continue;
                }
                for argument in &invocation.argv[1..] {
                    if argument == "--" || argument.starts_with('-') {
                        continue;
                    }
                    found.extend(touched_markdown(argument, scope));
                }
            }
        }
        _ => {}
    }
    found
}

/// Node `resolveTouchedPath`: a `.md` path that resolves inside the root (a sensitive segment is not looked at here; the
/// journal refuses its own directory when it snapshots).
fn touched_markdown(path: &str, scope: &AgentScope<'_>) -> Option<String> {
    if !path.ends_with(".md") {
        return None;
    }
    let resolved = resolve(path, scope);
    contained_relative(style(), scope.root, &resolved).map(|_| resolved)
}

#[cfg(test)]
#[path = "memory_agent_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "dream_touched_tests.rs"]
mod touched_tests;
