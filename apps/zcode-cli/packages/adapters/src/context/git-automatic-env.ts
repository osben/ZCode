import { posix, win32 } from "node:path";
import { splitWindowsPath } from "../exec/windows-executable.js";

export type ConfigPair = readonly [key: string, value: string];

// Hardening for automatic git: resolve git to an absolute path from PATH and attach the same
// config overrides and environment to every command.
// Rules live in the Git snapshot section of docs/design/v2/loop/meta-user-context.md.

const GIT_HOOK_NAMES = [
  "applypatch-msg",
  "pre-applypatch",
  "post-applypatch",
  "pre-commit",
  "pre-merge-commit",
  "prepare-commit-msg",
  "commit-msg",
  "post-commit",
  "pre-rebase",
  "post-checkout",
  "post-merge",
  "pre-push",
  "pre-receive",
  "update",
  "proc-receive",
  "post-receive",
  "post-update",
  "reference-transaction",
  "push-to-checkout",
  "pre-auto-gc",
  "post-rewrite",
  "sendemail-validate",
  "fsmonitor-watchman",
  "p4-changelist",
  "p4-prepare-changelist",
  "p4-post-changelist",
  "p4-pre-submit",
  "post-index-change",
] as const;

const GIT_CONTEXT_ENV = {
  GIT_ALLOW_PROTOCOL: "/",
  GIT_CONFIG_PARAMETERS: [
    "'alias.remote-none=version'",
    "'alias.remote-none.command=version'",
    "'alias.remote-/.command=version'",
    "'fetch.bundleURI='",
    "'help.autocorrect=0'",
  ].join(" "),
  GIT_NO_LAZY_FETCH: "1",
  GIT_NO_REPLACE_OBJECTS: "1",
  GIT_TERMINAL_PROMPT: "0",
  GIT_LFS_SKIP_SMUDGE: "1",
  GIT_SSH_COMMAND: "false",
} as const;

// These inherited variables would make git read a different repository or config; strip them
// case-insensitively.
const INHERITED_GIT_ENV = new Set([
  "GIT_DIR",
  "GIT_WORK_TREE",
  "GIT_COMMON_DIR",
  "GIT_INDEX_FILE",
  "GIT_CEILING_DIRECTORIES",
  "GIT_DISCOVERY_ACROSS_FILESYSTEM",
  "GIT_OBJECT_DIRECTORY",
  "GIT_ALTERNATE_OBJECT_DIRECTORIES",
  "GIT_SHALLOW_FILE",
  "GIT_NAMESPACE",
  "GIT_IMPLICIT_WORK_TREE",
  "GIT_REFERENCE_BACKEND",
  "GIT_CONFIG_COUNT",
  "GIT_CONFIG_PARAMETERS",
  "GIT_CONFIG_GLOBAL",
  "GIT_CONFIG_SYSTEM",
  "GIT_CONFIG",
]);
const INHERITED_GIT_CONFIG_ENTRY = /^GIT_CONFIG_(KEY|VALUE)_\d+$/i;
const POSIX_NULL_DEVICE = "/dev/null";
const WINDOWS_NULL_DEVICE = "\\\\.\\NUL";
// Same as Node spawning by bare name: try .com then .exe in each directory, ignoring PATHEXT;
// .cmd / .bat cannot start without a shell.
export const WINDOWS_SPAWNABLE_EXTENSIONS = [".com", ".exe"] as const;

interface AutomaticGitConfig {
  /** `-c` arguments prefixed to the command. */
  args: readonly string[];
  /** GIT_CONFIG_COUNT / KEY / VALUE mirror of the same config set. */
  env: Readonly<Record<string, string>>;
}

// Config overrides depend only on the platform; build once per platform instead of twice per command.
const automaticGitConfigs = new Map<NodeJS.Platform, AutomaticGitConfig>();

function automaticGitConfig(platform: NodeJS.Platform): AutomaticGitConfig {
  const cached = automaticGitConfigs.get(platform);
  if (cached) return cached;
  const pairs: ReadonlyArray<readonly [string, string]> = [
    ["core.fsmonitor", ""],
    ["core.hooksPath", nullDevice(platform)],
    ["core.askPass", ""],
    ["protocol.ext.allow", "never"],
    ["submodule.recurse", "false"],
    ["log.showSignature", "false"],
    ["format.pretty", "medium"],
    ["gc.auto", "0"],
    ["maintenance.auto", "false"],
    ...GIT_HOOK_NAMES.map((hook) => [`hook.${hook}.enabled`, "false"] as const),
  ];
  const env: Record<string, string> = { GIT_CONFIG_COUNT: String(pairs.length) };
  pairs.forEach(([key, value], index) => {
    env[`GIT_CONFIG_KEY_${index}`] = key;
    env[`GIT_CONFIG_VALUE_${index}`] = value;
  });
  const config = { args: pairs.flatMap(([key, value]) => ["-c", `${key}=${value}`]), env };
  automaticGitConfigs.set(platform, config);
  return config;
}

function nullDevice(platform: NodeJS.Platform): string {
  return platform === "win32" ? WINDOWS_NULL_DEVICE : POSIX_NULL_DEVICE;
}

/** Full arguments for an automatic git command: config overrides first, then the command. */
export function automaticGitArgs(
  args: readonly string[],
  platform: NodeJS.Platform = process.platform,
  extraConfig: readonly ConfigPair[] = [],
): string[] {
  // The env mirror carries every extra entry; `-c` only gets names it can express.
  const extraArgs = extraConfig
    .filter(([key]) => !key.includes("="))
    .flatMap(([key, value]) => ["-c", `${key}=${value}`]);
  return [...automaticGitConfig(platform).args, ...extraArgs, ...args];
}

/** Environment for automatic git commands: drop inherited repository/config selection variables,
 *  add fixed safety variables and the config mirror. */
export function automaticGitEnv(
  baseEnv: NodeJS.ProcessEnv,
  platform: NodeJS.Platform = process.platform,
  extraConfig: readonly ConfigPair[] = [],
): NodeJS.ProcessEnv {
  const fixed = automaticGitConfig(platform).env;
  const mirrored: Record<string, string> = { ...fixed };
  // Append after the fixed entries; the base count is the fixed list, inherited ones are dropped.
  const baseCount = Number.parseInt(fixed.GIT_CONFIG_COUNT ?? "0", 10);
  extraConfig.forEach(([key, value], offset) => {
    mirrored[`GIT_CONFIG_KEY_${baseCount + offset}`] = key;
    mirrored[`GIT_CONFIG_VALUE_${baseCount + offset}`] = value;
  });
  if (extraConfig.length > 0) mirrored.GIT_CONFIG_COUNT = String(baseCount + extraConfig.length);
  const setKeys = new Set([...Object.keys(GIT_CONTEXT_ENV), ...Object.keys(mirrored)]);
  const env: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(baseEnv)) {
    const upper = key.toUpperCase();
    // Drop same-name variables with different casing too; on Windows they are the same variable.
    const replaced = setKeys.has(upper) && key !== upper;
    if (INHERITED_GIT_ENV.has(upper) || INHERITED_GIT_CONFIG_ENTRY.test(key) || replaced) continue;
    env[key] = value;
  }
  Object.assign(env, GIT_CONTEXT_ENV, mirrored);
  env.GIT_PROXY_COMMAND = baseEnv.GIT_PROXY_COMMAND ?? "";
  // Variable names are case-insensitive on Windows; elsewhere only handle the variable named PATH.
  for (const key of Object.keys(env)) {
    const isPath = platform === "win32" ? key.toUpperCase() === "PATH" : key === "PATH";
    const value = env[key];
    if (isPath && value !== undefined) env[key] = absolutePathEntries(value, platform);
  }
  return env;
}

/**
 * Keep only absolute PATH entries so git never launches external programs from the working
 * directory; fall back to the null device when none remain.
 * Fix rationale: the old code split on ":" regardless of platform and kept only "/"-prefixed
 * entries. The desktop host starts the Agent with an uppercase PATH on Windows, all Windows
 * entries were dropped, git could not find git-lfs and other external programs, status failed on
 * LFS repositories, and the snapshot showed clean.
 */
function absolutePathEntries(value: string, platform: NodeJS.Platform): string {
  const pathApi = platform === "win32" ? win32 : posix;
  const entries = platform === "win32" ? splitWindowsPath(value) : value.split(posix.delimiter);
  const kept = entries.filter((entry) => isFullPathEntry(entry, platform));
  return kept.length > 0 ? kept.join(pathApi.delimiter) : nullDevice(platform);
}

/** PATH entries that do not depend on the process directory. Windows accepts only drive-letter
 *  or UNC prefixes; `\dir` resolves against the current drive and its root is a single character. */
export function isFullPathEntry(entry: string, platform: NodeJS.Platform): boolean {
  return platform === "win32"
    ? win32.isAbsolute(entry) && win32.parse(entry).root.length > 1
    : posix.isAbsolute(entry);
}
