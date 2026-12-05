import { execFile as execFileCallback } from "node:child_process";
import { constants } from "node:fs";
import { access, realpath, stat } from "node:fs/promises";
import { dirname, join, posix, win32 } from "node:path";
import { promisify } from "node:util";
import type { GitContext } from "@zcode/contracts";
import { getWindowsEnvValue, splitWindowsPath } from "../exec/windows-executable.js";
import {
  automaticGitArgs,
  automaticGitEnv,
  isFullPathEntry,
  WINDOWS_SPAWNABLE_EXTENSIONS,
  type ConfigPair,
} from "./git-automatic-env.js";

export { automaticGitEnv };

const DEFAULT_GIT_COMMAND_TIMEOUT_MS = 3000;
const DEFAULT_COMMAND_MAX_BUFFER_BYTES = 1024 * 1024;
const GIT_COMMAND = "git";
const GIT_STATUS_NOT_REPO = "not_repo" as const;
const GIT_STATUS_CLEAN = "clean" as const;
const GIT_STATUS_DIRTY = "dirty" as const;
const MAX_RECENT_COMMITS = 5;
const DEFAULT_MAIN_BRANCH_CANDIDATES = ["main", "master"] as const;
const MAX_GIT_STATUS_CONTEXT_CHARS = 2000;
const GIT_DIRECTORY_ENTRY = ".git";

const execFile = promisify(execFileCallback);

interface GitCommandResult {
  // git's own exit code; absent on timeout, cancellation, or failure to spawn.
  code: number | undefined;
  stderr: string;
  stdout: string;
}

interface ExecFileFailure extends Error {
  code?: number | string | null;
}

/**
 * Walk from the directory up to the filesystem root and return the first directory containing
 * `.git` (a directory or a worktree/submodule gitdir file both count). Symlinks are judged by
 * their target; a missing target does not count.
 * Fix rationale: the old git rev-parse check had no answer on timeout, cancellation, or missing
 * git, so callers had to record "not a repository" or re-run git on every request. Being in a
 * repository is a filesystem fact and does not require spawning git.
 */
export async function findGitRoot(directory: string): Promise<string | undefined> {
  for (let current = directory; ; current = dirname(current)) {
    if (await hasGitEntry(current)) return current;
    // Drive-letter, UNC, and POSIX roots are their own dirname.
    if (dirname(current) === current) return undefined;
  }
}

/**
 * Whether inside a repository: search upward from the directory's real path, where git itself runs.
 * Fix rationale: the old code searched from the path at open time (the link's own location). Links
 * pointing into a repository subdirectory were judged "not a repository"; links inside a repository
 * pointing outside were judged as repositories and every git command failed, leaving the model with
 * a fake snapshot assembled from defaults. If the real path cannot be read (e.g. the directory was
 * deleted), fall back to the path at open time.
 */
export async function resolveIsGitRepository(
  workingDirectory: string,
  // Pass the result when the caller already searched from the open-time path; reuse it directly
  // when the real path equals it, skipping the search.
  givenPathGitRoot?: string | null,
): Promise<boolean> {
  const realPath = await realpath(workingDirectory).catch(() => workingDirectory);
  if (givenPathGitRoot !== undefined && realPath === workingDirectory) {
    return givenPathGitRoot !== null;
  }
  return (await findGitRoot(realPath)) !== undefined;
}

export async function resolveGitSnapshot(
  workingDirectory: string,
  signal?: AbortSignal,
  // Pass the conclusion when the caller already searched for `.git`; skip the upward search.
  isGitRepository?: boolean,
): Promise<GitContext> {
  if (!(isGitRepository ?? (await resolveIsGitRepository(workingDirectory)))) {
    return { isGitRepository: false, gitStatus: GIT_STATUS_NOT_REPO };
  }

  // Fix rationale: with serial commands, a repository where git hangs had to wait through 7–9
  // three-second timeouts. The commands are independent; run them in parallel and assemble the
  // results into fixed fields — the bytes are identical to the serial version.
  const [gitBranch, gitMainBranch, gitUser, statusOutput, recentCommitOutput] = await Promise.all([
    resolveGitBranch(workingDirectory, signal),
    resolveMainBranch(workingDirectory, signal),
    resolveGitUser(workingDirectory, signal),
    readHardenedGitStatusOutput(workingDirectory, signal),
    readGitOutput(
      ["--no-optional-locks", "log", "--oneline", "-n", String(MAX_RECENT_COMMITS)],
      workingDirectory,
      signal,
    ),
  ]);
  const gitStatusLines = splitGitStatusForContext(statusOutput.trim());
  const recentCommits = splitNonEmptyLines(recentCommitOutput).slice(0, MAX_RECENT_COMMITS);

  return {
    isGitRepository: true,
    gitBranch,
    gitMainBranch,
    gitUser,
    gitStatus: gitStatusLines.length > 0 ? GIT_STATUS_DIRTY : GIT_STATUS_CLEAN,
    gitStatusLines,
    recentCommits,
  };
}

async function hasGitEntry(directory: string): Promise<boolean> {
  try {
    await stat(join(directory, GIT_DIRECTORY_ENTRY));
    return true;
  } catch {
    return false;
  }
}

async function resolveGitBranch(
  workingDirectory: string,
  signal: AbortSignal | undefined,
): Promise<string | undefined> {
  // Fix rationale: with no commits, rev-parse --abbrev-ref HEAD exits 128 and the branch name
  // degrades to HEAD. symbolic-ref only reads the symref and needs no commits; when detached
  // there is no symref, so still fall back to HEAD.
  const branch = await readTrimmedGitOutput(
    ["symbolic-ref", "--short", "-q", "HEAD"],
    workingDirectory,
    signal,
  );
  return branch || "HEAD";
}

async function resolveMainBranch(
  workingDirectory: string,
  signal: AbortSignal | undefined,
): Promise<string | undefined> {
  const remoteHead = await readTrimmedGitOutput(
    ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    workingDirectory,
    signal,
  );
  const originHeadBranch = remoteHead?.replace(/^origin\//, "");
  const candidates = originHeadBranch
    ? [originHeadBranch, ...DEFAULT_MAIN_BRANCH_CANDIDATES]
    : [...DEFAULT_MAIN_BRANCH_CANDIDATES];

  for (const candidate of candidates) {
    if (
      await gitCommandSucceeds(
        ["show-ref", "--verify", "--quiet", `refs/remotes/origin/${candidate}`],
        workingDirectory,
        signal,
      )
    ) {
      return candidate;
    }
  }

  return "main";
}

async function resolveGitUser(
  workingDirectory: string,
  signal: AbortSignal | undefined,
): Promise<string | undefined> {
  return readTrimmedGitOutput(["config", "user.name"], workingDirectory, signal);
}

async function gitCommandSucceeds(
  args: string[],
  workingDirectory: string,
  signal: AbortSignal | undefined,
): Promise<boolean> {
  const result = await execGitNoThrow(args, workingDirectory, signal);
  return result.code === 0;
}

async function readTrimmedGitOutput(
  args: string[],
  workingDirectory: string,
  signal: AbortSignal | undefined,
): Promise<string | undefined> {
  const output = await readGitOutput(args, workingDirectory, signal);
  const trimmed = output?.trim();
  return trimmed ? trimmed : undefined;
}

async function readGitOutput(
  args: string[],
  workingDirectory: string,
  signal: AbortSignal | undefined,
): Promise<string> {
  const result = await execGitNoThrow(args, workingDirectory, signal);
  return result.stdout;
}

// Reuse a found git within the process; a miss is not cached, so git installed later is picked up.
let gitExecutable: Promise<string | undefined> | undefined;

function resolveGitExecutable(): Promise<string | undefined> {
  // The lookup cannot fail: the only throwing read of the process directory happens for relative
  // entries, and an unreadable entry is skipped.
  gitExecutable ??= findExecutableOnPath(GIT_COMMAND, process.env).then((found) => {
    if (found === undefined) gitExecutable = undefined;
    return found;
  });
  return gitExecutable;
}

const GIT_STATUS_ARGS = ["--no-optional-locks", "status", "--short", "--ignore-submodules=dirty"];
// Lists every configured filter driver; exit 1 means there is none.
const GIT_FILTER_PROBE_ARGS = [
  "config",
  "--includes",
  "--null",
  "--name-only",
  "--get-regexp",
  "^filter\\..*\\.(clean|smudge|process|required)$",
];
const FILTER_KEY_PREFIX = "filter.";

/** Driver names from NUL separated `--name-only` output; null when a key is not a filter key. */
function parseSnapshotGitFilterDrivers(output: string): string[] | null {
  const names = new Set<string>();
  for (const key of output.split("\0")) {
    if (key.length === 0) continue;
    const lastDot = key.lastIndexOf(".");
    if (!key.toLowerCase().startsWith(FILTER_KEY_PREFIX) || lastDot < FILTER_KEY_PREFIX.length) {
      return null;
    }
    names.add(key.slice(FILTER_KEY_PREFIX.length, lastDot));
  }
  return [...names];
}

/** GIT_CONFIG_COUNT and its KEY/VALUE variables exist since Git 2.31. */
function supportsSnapshotGitConfigCount(versionOutput: string): boolean {
  const match = versionOutput.match(/git version (\d+)\.(\d+)/i);
  if (!match) return false;
  const major = Number.parseInt(match[1] ?? "", 10);
  const minor = Number.parseInt(match[2] ?? "", 10);
  return major > 2 || (major === 2 && minor >= 31);
}

function buildDisabledFilterConfigPairs(names: readonly string[]): ConfigPair[] {
  const pairs: ConfigPair[] = [];
  for (const name of names) {
    pairs.push([`filter.${name}.clean`, ""]);
    pairs.push([`filter.${name}.process`, ""]);
    pairs.push([`filter.${name}.smudge`, ""]);
    pairs.push([`filter.${name}.required`, "false"]);
  }
  return pairs;
}

async function readGitVersionOutput(
  executable: string,
  workingDirectory: string,
  signal: AbortSignal | undefined,
): Promise<string> {
  try {
    const result = await execFile(executable, ["--version"], {
      cwd: workingDirectory,
      encoding: "utf8",
      env: automaticGitEnv(process.env),
      maxBuffer: DEFAULT_COMMAND_MAX_BUFFER_BYTES,
      signal,
      timeout: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      windowsHide: true,
    });
    return outputToString(result.stdout);
  } catch {
    return "";
  }
}

/**
 * `git status` can run filter.<name>.clean programs from the repository config. Probe the
 * configured drivers first and blank them for this one call. If the probe fails, the status is
 * left out (empty) instead of running unguarded.
 */
async function readHardenedGitStatusOutput(
  workingDirectory: string,
  signal: AbortSignal | undefined,
): Promise<string> {
  const probe = await execGitNoThrow([...GIT_FILTER_PROBE_ARGS], workingDirectory, signal);
  if (probe.code !== 0 && probe.code !== 1) return "";
  const names = probe.code === 0 ? parseSnapshotGitFilterDrivers(probe.stdout) : [];
  if (names === null) return "";
  if (names.length === 0) return (await execGitNoThrow([...GIT_STATUS_ARGS], workingDirectory, signal)).stdout;
  if (names.some((name) => name.includes("="))) {
    // A `-c name=value` argument cannot carry such a name; only the env form can.
    const executable = await resolveGitExecutable();
    if (executable === undefined) return "";
    const version = await readGitVersionOutput(executable, workingDirectory, signal);
    if (!supportsSnapshotGitConfigCount(version)) return "";
  }
  const extra = buildDisabledFilterConfigPairs(names);
  return (await execGitNoThrow([...GIT_STATUS_ARGS], workingDirectory, signal, extra)).stdout;
}

async function execGitNoThrow(
  args: string[],
  workingDirectory: string,
  signal: AbortSignal | undefined,
  extraConfig: readonly ConfigPair[] = [],
): Promise<GitCommandResult> {
  const executable = await resolveGitExecutable();
  // git not found is the same as git failing to spawn: no exit code, empty output.
  if (executable === undefined) return { code: undefined, stderr: "", stdout: "" };
  try {
    // Fix rationale: automatic git is not a tool call and skips permission checks. Executing by
    // bare name with a fully inherited environment used to run a git.exe from the workspace on
    // Windows, execute repo-configured fsmonitor and hooks, and an inherited GIT_DIR made the
    // snapshot read a different repository. Now use the absolute path from PATH, with a fixed
    // config override and environment on every command.
    const result = await execFile(executable, automaticGitArgs(args, process.platform, extraConfig), {
      cwd: workingDirectory,
      encoding: "utf8",
      env: automaticGitEnv(process.env, process.platform, extraConfig),
      maxBuffer: DEFAULT_COMMAND_MAX_BUFFER_BYTES,
      // git ends immediately when the request is cancelled; no need to wait out the 3s timeout.
      signal,
      timeout: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      windowsHide: true,
    });
    return {
      code: 0,
      stderr: outputToString(result.stderr),
      stdout: outputToString(result.stdout),
    };
  } catch (error) {
    const failure = error as ExecFileFailure;
    return {
      code: typeof failure.code === "number" ? failure.code : undefined,
      // Discard stdout/stderr when the command fails so unreliable error output does not enter provider-visible Git context.
      stderr: "",
      stdout: "",
    };
  }
}

export interface ExecutableLookupOptions {
  /** Base directory for relative PATH entries; defaults to the process directory. */
  cwd?: string;
  platform?: NodeJS.Platform;
  isExecutableFile?: (path: string) => Promise<boolean>;
}

/**
 * Find an executable on PATH and return its absolute path; undefined when not found.
 * Fix rationale: with a bare name, execFile searches cwd first on Windows (libuv search_path),
 * so a git.exe dropped in the workspace would be run by automatic git. Only PATH entries are
 * searched here; the working directory is not added.
 */
export async function findExecutableOnPath(
  name: string,
  env: NodeJS.ProcessEnv,
  options: ExecutableLookupOptions = {},
): Promise<string | undefined> {
  const platform = options.platform ?? process.platform;
  const pathApi = platform === "win32" ? win32 : posix;
  const isExecutableFile = options.isExecutableFile ?? defaultIsExecutableFile(platform);
  const directories =
    platform === "win32"
      ? splitWindowsPath(getWindowsEnvValue(env, "PATH") ?? "")
      : (env.PATH ?? "").split(posix.delimiter).filter((entry) => entry.length > 0);
  const fileNames =
    platform === "win32"
      ? WINDOWS_SPAWNABLE_EXTENSIONS.map((extension) => name + extension)
      : [name];
  for (const directory of directories) {
    // Fix rationale: the old code read the process directory before searching, and process.cwd()
    // throws when that directory is deleted, hiding even a git at an absolute PATH location. Now
    // only relative entries read the process directory; an unreadable entry is skipped.
    const base = isFullPathEntry(directory, platform)
      ? directory
      : resolveRelativeEntry(directory, options.cwd, pathApi);
    if (base === undefined) continue;
    for (const fileName of fileNames) {
      const candidate = pathApi.join(base, fileName);
      if (await isExecutableFile(candidate)) return candidate;
    }
  }
  return undefined;
}

function resolveRelativeEntry(
  entry: string,
  cwd: string | undefined,
  pathApi: typeof posix,
): string | undefined {
  try {
    return pathApi.resolve(cwd ?? process.cwd(), entry);
  } catch {
    return undefined;
  }
}

function defaultIsExecutableFile(platform: NodeJS.Platform): (path: string) => Promise<boolean> {
  return async (path) => {
    try {
      if (!(await stat(path)).isFile()) return false;
      if (platform !== "win32") await access(path, constants.X_OK);
      return true;
    } catch {
      return false;
    }
  };
}

function outputToString(output: Buffer | string | undefined): string {
  if (typeof output === "string") {
    return output;
  }
  return output?.toString("utf8") ?? "";
}

function splitGitStatusForContext(status: string): string[] {
  if (status.length === 0) {
    return [];
  }

  const boundedStatus =
    status.length > MAX_GIT_STATUS_CONTEXT_CHARS
      ? `${status.substring(0, MAX_GIT_STATUS_CONTEXT_CHARS)}
... (truncated because it exceeds 2k characters. If you need more information, run "git status" using ${gitStatusToolName()})`
      : status;

  // Match the upstream CLI: truncate git status at 2k characters, not by file count, to avoid changing the shape of the provider-visible prompt.
  return boundedStatus.split(/\r?\n/u).filter((line) => line.length > 0);
}

function gitStatusToolName(): "Bash" | "PowerShell" {
  return process.platform === "win32" ? "PowerShell" : "Bash";
}

function splitNonEmptyLines(value: string | undefined): string[] {
  if (!value) {
    return [];
  }

  return value
    .split(/\r?\n/u)
    .map((line) => line.trimEnd())
    .filter((line) => line.length > 0);
}
