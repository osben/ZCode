//! Keeps automatic read-only git commands from starting external programs through
//! repository-configured filter drivers (`filter.<name>.clean|smudge|process`).
//!
//! Mirrors upstream ZCode 4.1.2 (specs/git-filter-drivers-no-exec.md): before `status`, `diff`,
//! `diff-files`, `diff-index`, `diff-tree`, `show` and `log` the configured driver names are
//! listed with `git config --get-regexp`, then each driver's commands are blanked for that one
//! call. Git 2.31+ takes the overrides as `GIT_CONFIG_COUNT` entries, older git as `-c` arguments.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const GUARDED: [&str; 7] = [
    "status",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "show",
    "log",
];
const PROBE_ARGS: [&str; 6] = [
    "config",
    "--includes",
    "--null",
    "--name-only",
    "--get-regexp",
    "^filter\\..*\\.(clean|smudge|process|required)$",
];
/// The probe itself never runs hooks or fsmonitor.
const NO_HOOKS: [&str; 4] = ["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor="];
const COUNT: &str = "GIT_CONFIG_COUNT";

/// The subcommand of a git argument list: the first word that is not an option or a `-c` pair.
fn subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if *arg == "-c" {
            rest.next();
        } else if !arg.starts_with('-') {
            return Some(arg);
        }
    }
    None
}

pub(crate) fn is_guarded(args: &[&str]) -> bool {
    subcommand(args).is_some_and(|name| GUARDED.contains(&name))
}

/// Driver names from NUL separated `--name-only` output; None when a key is not a filter key.
pub(crate) fn parse_driver_names(output: &str) -> Option<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for key in output.split('\0').filter(|key| !key.is_empty()) {
        let last_dot = key.rfind('.')?;
        let prefix = key.get(.."filter.".len())?;
        if !prefix.eq_ignore_ascii_case("filter.") || last_dot < "filter.".len() {
            return None;
        }
        let name = key.get("filter.".len()..last_dot)?;
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    Some(names)
}

pub(crate) fn parse_version(output: &str) -> Option<(u32, u32)> {
    let rest = output
        .to_ascii_lowercase()
        .split_once("git version ")?
        .1
        .to_owned();
    let mut numbers = rest
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty());
    let major = numbers.next()?.parse().ok()?;
    let minor = numbers.next()?.parse().ok()?;
    Some((major, minor))
}

/// `GIT_CONFIG_COUNT` exists since git 2.31.
pub(crate) fn supports_config_count(version: Option<(u32, u32)>) -> bool {
    version.is_some_and(|(major, minor)| major > 2 || (major == 2 && minor >= 31))
}

fn disabled_entries(names: &[String]) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for name in names {
        entries.push((format!("filter.{name}.clean"), String::new()));
        entries.push((format!("filter.{name}.process"), String::new()));
        entries.push((format!("filter.{name}.smudge"), String::new()));
        entries.push((format!("filter.{name}.required"), "false".to_owned()));
    }
    entries
}

/// Where the overrides go: env entries on new git, `-c` arguments on old git.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Injection {
    pub(crate) env_entries: Vec<(String, String)>,
    pub(crate) config_args: Vec<String>,
}

pub(crate) fn build_injection(
    names: &[String],
    version: Option<(u32, u32)>,
) -> Result<Injection, String> {
    if names.is_empty() {
        return Ok(Injection {
            env_entries: Vec::new(),
            config_args: Vec::new(),
        });
    }
    let entries = disabled_entries(names);
    if supports_config_count(version) {
        return Ok(Injection {
            env_entries: entries,
            config_args: Vec::new(),
        });
    }
    if names.iter().any(|name| name.contains('=')) {
        return Err(
            "Refusing to run read-only Git command: filter driver name contains '=' \
                    and Git < 2.31 does not support GIT_CONFIG_COUNT."
                .to_owned(),
        );
    }
    Ok(Injection {
        env_entries: Vec::new(),
        config_args: entries
            .into_iter()
            .flat_map(|(key, value)| ["-c".to_owned(), format!("{key}={value}")])
            .collect(),
    })
}

/// Appends `extra` after the `GIT_CONFIG_COUNT` entries already in `env`; other variables stay.
pub(crate) fn merge_config_env(env: &mut BTreeMap<String, String>, extra: &[(String, String)]) {
    if extra.is_empty() {
        return;
    }
    let mut count = 0usize;
    let mut keys: BTreeMap<usize, String> = BTreeMap::new();
    let mut values: BTreeMap<usize, String> = BTreeMap::new();
    let mut rest = BTreeMap::new();
    for (name, value) in std::mem::take(env) {
        let upper = name.to_ascii_uppercase();
        if upper == COUNT {
            if let Ok(parsed) = value.parse::<usize>() {
                count = parsed;
            }
        } else if let Some((index, is_key)) = config_slot(&upper) {
            if is_key {
                keys.insert(index, value);
            } else {
                values.insert(index, value);
            }
        } else {
            rest.insert(name, value);
        }
    }
    let mut merged: Vec<(String, String)> = (0..count)
        .filter_map(|index| Some((keys.remove(&index)?, values.remove(&index)?)))
        .collect();
    merged.extend(extra.iter().cloned());
    rest.insert(COUNT.to_owned(), merged.len().to_string());
    for (index, (key, value)) in merged.into_iter().enumerate() {
        rest.insert(format!("GIT_CONFIG_KEY_{index}"), key);
        rest.insert(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    *env = rest;
}

fn config_slot(upper: &str) -> Option<(usize, bool)> {
    let (is_key, digits) = if let Some(digits) = upper.strip_prefix("GIT_CONFIG_KEY_") {
        (true, digits)
    } else {
        (false, upper.strip_prefix("GIT_CONFIG_VALUE_")?)
    };
    Some((digits.parse().ok()?, is_key))
}

/// Arguments and environment for one guarded command.
pub(crate) struct Prepared {
    pub(crate) args: Vec<String>,
    pub(crate) env: BTreeMap<String, String>,
}

async fn capture(
    cwd: &Path,
    env: &BTreeMap<String, String>,
    args: &[&str],
) -> Option<(Option<i32>, String)> {
    let mut command = rust_cli_proc::command("git");
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    Some((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

/// Resolves the driver overrides for `args`. `Err` means the command must not run: the filter
/// configuration could not be inspected (fail closed, like upstream).
pub(crate) async fn prepare(
    cwd: &Path,
    env: &BTreeMap<String, String>,
    args: &[&str],
) -> Result<Prepared, String> {
    let mut prepared_args: Vec<String> = Vec::new();
    let mut prepared_env = env.clone();
    if is_guarded(args) {
        let probe_args: Vec<&str> = NO_HOOKS.iter().chain(PROBE_ARGS.iter()).copied().collect();
        let Some((code, stdout)) = capture(cwd, env, &probe_args).await else {
            return Err(
                "Failed to inspect Git filter configuration before read-only Git command."
                    .to_owned(),
            );
        };
        let names = match code {
            Some(0) => parse_driver_names(&stdout)
                .ok_or_else(|| "Failed to parse Git filter configuration output.".to_owned())?,
            Some(1) => Vec::new(),
            _ => {
                return Err(
                    "Failed to inspect Git filter configuration before read-only Git command."
                        .to_owned(),
                );
            }
        };
        if !names.is_empty() {
            let version = capture(cwd, env, &["--version"])
                .await
                .and_then(|(_, out)| parse_version(&out));
            let injection = build_injection(&names, version)?;
            merge_config_env(&mut prepared_env, &injection.env_entries);
            prepared_args.extend(injection.config_args);
        }
    }
    prepared_args.extend(args.iter().map(|arg| (*arg).to_owned()));
    Ok(Prepared {
        args: prepared_args,
        env: prepared_env,
    })
}

#[cfg(test)]
#[path = "git_filters_tests.rs"]
mod tests;
