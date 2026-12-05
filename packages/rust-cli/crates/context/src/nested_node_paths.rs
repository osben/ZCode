//! Fork: the path rules of Node's nested AGENTS.md discovery (core `context/nested-instructions/touched-paths.ts` and
//! `tool/path-normalization.ts`). They are not the rules of the file tools: a nested path is not trimmed, not NFC
//! rewritten on posix, and `~` is not expanded. The comparison key folds letter case on win32 and darwin.

use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_kernel_api::env_path::nfc;

/// The path helpers of one platform.
#[derive(Clone, Copy)]
pub(crate) struct Paths {
    style: PathStyle,
    windows: bool,
    /// win32 and darwin compare paths without letter case (the default APFS volume is case-insensitive).
    fold: bool,
}

impl Paths {
    pub(crate) fn new(platform: &str) -> Self {
        let windows = platform == "win32";
        Self {
            style: PathStyle::of_platform(platform),
            windows,
            fold: windows || platform == "darwin",
        }
    }

    pub(crate) fn normalize(self, path: &str) -> String {
        self.style.normalize(path)
    }

    pub(crate) fn dirname(self, path: &str) -> String {
        self.style.dirname(path)
    }

    pub(crate) fn join(self, dir: &str, name: &str) -> String {
        self.style.join(dir, &[name])
    }

    /// Node `normalizeForLookup`: win32 turns a Git Bash `/c/x` into `C:\x`, drops the extended prefix and writes the
    /// drive letter in capitals; posix only normalizes.
    fn prepare(self, value: &str) -> String {
        if !self.windows {
            return self.style.normalize(value);
        }
        let aliased = git_bash_to_drive(value);
        let normalized = self.style.normalize(&aliased);
        nfc(&capital_drive(&strip_extended_prefix(&normalized)))
    }

    /// Node `resolveNestedInstructionPath`: an absolute value as it is, a relative one against the live cwd.
    pub(crate) fn resolve(self, value: &str, cwd: &str) -> String {
        let value = self.prepare(value);
        if self.style.is_absolute(&value) {
            return value;
        }
        self.style.resolve(&self.prepare(cwd), &value, None)
    }

    /// Node `nestedInstructionKey`: the comparison key of a path.
    pub(crate) fn key(self, path: &str) -> String {
        let normalized = if self.windows {
            self.prepare(path)
        } else {
            nfc(&self.style.normalize(path))
        };
        if self.fold {
            normalized.to_lowercase()
        } else {
            normalized
        }
    }

    /// Node `isStrictlyInsideWorkspace`: below `root`, not equal to it, by the same keys that dedupe uses.
    pub(crate) fn strictly_inside(self, candidate: &str, root: &str) -> bool {
        let relative = self.relative(&self.key(root), &self.key(candidate));
        let outside = relative == ".."
            || relative.starts_with(&format!("..{}", self.style.separator()))
            || self.style.is_absolute(&relative);
        !relative.is_empty() && !outside
    }

    /// The number of folders between the root and a folder: both are keys.
    pub(crate) fn depth(self, key: &str, root_key: &str) -> usize {
        self.relative(root_key, key)
            .split(self.style.separator())
            .count()
    }

    /// The path shown in `Instructions from:`: relative to the root, with `/` separators.
    pub(crate) fn display(self, root: &str, file: &str) -> String {
        self.relative(root, file).replace('\\', "/")
    }

    fn same(self, left: &str, right: &str) -> bool {
        if self.windows {
            left.to_lowercase() == right.to_lowercase()
        } else {
            left == right
        }
    }

    /// The root of a path and its segments below it.
    fn split(self, path: &str) -> (String, Vec<String>) {
        let normalized = self.style.normalize(path);
        let list = self.style.ancestors(&normalized);
        let root = match list.first() {
            Some(first) => self.style.parent(first).unwrap_or_default(),
            None => normalized,
        };
        let segments = list.iter().map(|dir| self.style.file_name(dir)).collect();
        (root, segments)
    }

    /// Node `path.relative(from, to)` for absolute paths: win32 compares without letter case and gives the spelling of
    /// `to`; posix compares exactly.
    pub(crate) fn relative(self, from: &str, to: &str) -> String {
        let (from_root, from_segments) = self.split(from);
        let (to_root, to_segments) = self.split(to);
        if !self.same(&from_root, &to_root) {
            return self.style.normalize(to);
        }
        let common = from_segments
            .iter()
            .zip(&to_segments)
            .take_while(|(left, right)| self.same(left, right))
            .count();
        let separator = self.style.separator().to_string();
        let mut parts: Vec<&str> = vec![".."; from_segments.len() - common];
        parts.extend(to_segments[common..].iter().map(String::as_str));
        parts.join(&separator)
    }
}

/// `/c/x` to `C:\x` (Node `normalizeWindowsDriveAlias`).
fn git_bash_to_drive(path: &str) -> String {
    let bytes = path.as_bytes();
    let alias =
        bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b'/';
    if !alias {
        return path.to_owned();
    }
    let drive = char::from(bytes[1]).to_ascii_uppercase();
    format!("{drive}:{}", path[2..].replace('/', "\\"))
}

/// `\\?\C:\x` to `C:\x` and `\\?\UNC\s\x` to `\\s\x` (Node `stripWindowsExtendedPathPrefix`).
fn strip_extended_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("\\\\?\\UNC\\") {
        return format!("\\\\{rest}");
    }
    if let Some(rest) = path.strip_prefix("\\\\?\\")
        && path.len() >= 7
        && path.as_bytes()[5] == b':'
    {
        return rest.to_owned();
    }
    path.to_owned()
}

/// `c:\x` to `C:\x` (Node `canonicalizeWindowsDriveLetter`).
fn capital_drive(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let mut out = String::with_capacity(path.len());
        out.push(char::from(bytes[0]).to_ascii_uppercase());
        out.push_str(&path[1..]);
        return out;
    }
    path.to_owned()
}
