// Keeps read-only Git commands from starting external programs through repository-configured
// filter drivers (filter.<name>.clean / smudge / process). Mirrors upstream ZCode 4.1.2
// (specs/git-filter-drivers-no-exec.md).

export interface GitVersion {
  major: number;
  minor: number;
  patch: number;
}

/** Subcommands that can run a filter driver while reading the index or worktree. */
const FILTER_GUARDED_SUBCOMMANDS = new Set([
  "status",
  "diff",
  "diff-files",
  "diff-index",
  "diff-tree",
  "show",
  "log",
]);

/** Probe: names every configured filter driver (exit 1 means none). */
export const GIT_FILTER_PROBE_ARGS = [
  "config",
  "--includes",
  "--null",
  "--name-only",
  "--get-regexp",
  "^filter\\..*\\.(clean|smudge|process|required)$",
] as const;

const FILTER_PREFIX = "filter.";
const GIT_CONFIG_ENTRY_KEY = /^GIT_CONFIG_(KEY|VALUE)_(\d+)$/i;

export type GitConfigEntry = readonly [key: string, value: string];

export function shouldDisableGitFilters(args: readonly string[]): boolean {
  const subcommand = args[0];
  return subcommand !== undefined && FILTER_GUARDED_SUBCOMMANDS.has(subcommand);
}

export function parseGitVersion(output: string): GitVersion | null {
  const match = output.match(/git version (\d+)\.(\d+)(?:\.(\d+))?/i);
  if (!match) return null;
  const major = Number.parseInt(match[1] ?? "", 10);
  const minor = Number.parseInt(match[2] ?? "", 10);
  const patch = match[3] ? Number.parseInt(match[3], 10) : 0;
  if (![major, minor, patch].every(Number.isFinite)) return null;
  return { major, minor, patch };
}

/** GIT_CONFIG_COUNT / KEY_n / VALUE_n exist since Git 2.31. */
export function supportsGitConfigCount(version: GitVersion | null): boolean {
  if (!version) return false;
  return version.major > 2 || (version.major === 2 && version.minor >= 31);
}

/** Driver names from the NUL-separated `--name-only` output; null when a key is not a filter key. */
export function parseGitFilterDriverNames(output: string): string[] | null {
  const names = new Set<string>();
  for (const key of output.split("\0")) {
    if (key.length === 0) continue;
    const lastDot = key.lastIndexOf(".");
    if (!key.toLowerCase().startsWith(FILTER_PREFIX) || lastDot < FILTER_PREFIX.length) {
      return null;
    }
    names.add(key.slice(FILTER_PREFIX.length, lastDot));
  }
  return [...names];
}

export function buildDisabledFilterConfigEntries(names: readonly string[]): GitConfigEntry[] {
  const entries: GitConfigEntry[] = [];
  for (const name of names) {
    entries.push([`filter.${name}.clean`, ""]);
    entries.push([`filter.${name}.process`, ""]);
    entries.push([`filter.${name}.smudge`, ""]);
    entries.push([`filter.${name}.required`, "false"]);
  }
  return entries;
}

export type FilterOverrideInjection =
  | { ok: true; envEntries: GitConfigEntry[]; configArgs: string[] }
  | { ok: false; error: string };

export function buildFilterOverrideInjection(
  names: readonly string[],
  version: GitVersion | null,
): FilterOverrideInjection {
  if (names.length === 0) return { ok: true, envEntries: [], configArgs: [] };
  const entries = buildDisabledFilterConfigEntries(names);
  if (supportsGitConfigCount(version)) return { ok: true, envEntries: entries, configArgs: [] };
  // `-c name=value` cannot carry a driver name that itself contains "=".
  if (names.some((name) => name.includes("="))) {
    return {
      ok: false,
      error:
        "Refusing to run read-only Git command: filter driver name contains '=' and Git < 2.31 does not support GIT_CONFIG_COUNT.",
    };
  }
  return {
    ok: true,
    envEntries: [],
    configArgs: entries.flatMap(([key, value]) => ["-c", `${key}=${value}`]),
  };
}

/** Append entries after any GIT_CONFIG_COUNT entries already in the env; other variables stay. */
export function mergeGitConfigEnv(
  env: NodeJS.ProcessEnv,
  extra: readonly GitConfigEntry[],
): NodeJS.ProcessEnv {
  if (extra.length === 0) return env;
  let count = 0;
  const keys = new Map<number, string>();
  const values = new Map<number, string>();
  const rest: NodeJS.ProcessEnv = {};
  for (const [name, value] of Object.entries(env)) {
    if (name.toUpperCase() === "GIT_CONFIG_COUNT") {
      if (typeof value === "string" && /^\d+$/.test(value)) count = Number.parseInt(value, 10);
      continue;
    }
    const entry = name.match(GIT_CONFIG_ENTRY_KEY);
    if (entry) {
      const index = Number.parseInt(entry[2] ?? "", 10);
      if (typeof value === "string") {
        if ((entry[1] ?? "").toUpperCase() === "KEY") keys.set(index, value);
        else values.set(index, value);
      }
      continue;
    }
    rest[name] = value;
  }
  const merged: GitConfigEntry[] = [];
  for (let index = 0; index < count; index += 1) {
    const key = keys.get(index);
    const value = values.get(index);
    if (key !== undefined && value !== undefined) merged.push([key, value]);
  }
  merged.push(...extra);
  rest.GIT_CONFIG_COUNT = String(merged.length);
  merged.forEach(([key, value], index) => {
    rest[`GIT_CONFIG_KEY_${index}`] = key;
    rest[`GIT_CONFIG_VALUE_${index}`] = value;
  });
  return rest;
}
