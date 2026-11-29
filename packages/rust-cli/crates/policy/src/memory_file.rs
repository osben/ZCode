//! Fork (desktop App): Node's `memory.file.markdown` allow rule (specs/fork-rust-project-memory.md, section 1.4 and slice 3).
//!
//! Node `applyMemoryFilePermission` (`core/src/tool/executor/memory-file-permission.ts`) runs after the whole decision: a Write
//! or Edit whose resolved path is inside the session's memory root, ends in `.md` and has no sensitive segment is allowed, in
//! every mode that does not deny everything. It never replaces a deny (except the plan mode one), an always-ask, a project
//! ask rule or a PreToolUse hook ask. Here the rule is a step on the inner result of the decision chain, so the plan,
//! dont-ask and no-prompt rewrites of the outer chain never see an ask the rule already answered.

use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_kernel_api::tool_names;
use serde_json::Value;

use crate::chain::Inner;
use crate::check::AskKind;
use crate::paths::PathContext;

/// What a call does to the memory root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemoryTarget {
    /// The resolved path is somewhere under the root (Node `targetsMemoryFile`): an input a hook rewrites into the root is
    /// asked about again even when the rule would not allow it.
    pub(crate) inside: bool,
    /// Inside the root, a lower-case `.md` file and no sensitive segment: the allow rule applies.
    pub(crate) safe: bool,
}

/// Node's segment set, compared after [`normalize_segment`]. The Dream journal directory is in it, so a model never writes
/// a run snapshot.
const SENSITIVE_SEGMENTS: &[&str] = &[
    ".git",
    "hooks",
    ".husky",
    ".githooks",
    "node_modules",
    ".vscode",
    ".idea",
    "head",
    "config",
    "objects",
    "refs",
    ".claude",
    ".zcode",
    "skills",
    "commands",
    "agents",
    ".cargo",
    ".devcontainer",
    ".yarn",
    ".mvn",
    ".fork_dream-journal",
];

/// `path` relative to `root` when it is strictly inside it (Node's `isContainedRelativePath`: not empty, not `..`).
pub fn contained_relative(style: PathStyle, root: &str, path: &str) -> Option<String> {
    // A name that starts with `..\` is contained for `relative` on POSIX but not for Node's check, which also looks for a
    // backslash after the two dots.
    style.relative(root, path).filter(|relative| {
        !relative.is_empty()
            && relative != ".."
            && !relative.starts_with("../")
            && !relative.starts_with("..\\")
    })
}

/// Node `containsSensitiveMemoryPathSegment`: segments are split on both separators on every platform.
pub fn has_sensitive_segment(relative: &str) -> bool {
    relative
        .split(['/', '\\'])
        .any(|segment| SENSITIVE_SEGMENTS.contains(&normalize_segment(segment).as_str()))
}

/// Node `normalizeSensitiveSegment`: lower case, no zero-width or bidi marks, nothing from the first `:` on (an NTFS
/// stream), no trailing dots or spaces.
fn normalize_segment(segment: &str) -> String {
    let lower: String = segment
        .to_lowercase()
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{200c}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{206a}'..='\u{206f}'
                    | '\u{feff}'
            )
        })
        .collect();
    let head = lower.split(':').next().unwrap_or_default();
    head.trim_end_matches(['.', ' ']).to_owned()
}

/// The call's relation to the memory root, for Write and Edit only (Node `resolveMemoryFileTarget`). The path is resolved
/// the way the tool resolves it (trimmed, `~` expanded), so the rule judges the file that is really written.
pub(crate) fn classify(
    tool: &str,
    input: &Value,
    root: &str,
    paths: &PathContext,
) -> Option<MemoryTarget> {
    if tool != tool_names::WRITE && tool != tool_names::EDIT {
        return None;
    }
    let requested = input
        .get("file_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())?;
    let resolved = paths.resolve_input(requested);
    let relative = contained_relative(paths.style, root, &resolved)?;
    Some(MemoryTarget {
        inside: true,
        safe: resolved.ends_with(".md") && !has_sensitive_segment(&relative),
    })
}

/// The rule on an inner result: a plain ask (the mode's, a safety check's) becomes an allow. A deny, an always-ask and an ask
/// rule stay.
pub(crate) fn adjust(result: Inner, target: Option<MemoryTarget>) -> Inner {
    match (target, result) {
        (
            Some(MemoryTarget { safe: true, .. }),
            Inner::Ask {
                kind: AskKind::Other | AskKind::Safety,
                ..
            },
        ) => Inner::Allow {
            updated_input: None,
        },
        (_, result) => result,
    }
}

#[cfg(test)]
#[path = "memory_file_tests.rs"]
mod tests;
