/* eslint-disable max-lines */
import {
  appendFile,
  lstat,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { execFile } from "node:child_process";
import { tmpdir } from "node:os";
import { promisify } from "node:util";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import type {
  GitBranchMergeStatus,
  GitBranchMergeState,
  GitBranchMutationAction,
  GitBranchMutationIssue,
  GitBranchMutationResult,
  GitCommitGraphCommit,
  GitCommitGraphRef,
  GitDiffQuery,
  GitDiffResult,
  GitIdentity,
  GitLocalBranch,
  GitLocalBranchListResult,
  GitRepositoryRemotesResult,
  GitWorkspaceRepositoryInfo,
  GitWorktreeCreateResult,
  GitWorktreeExcludeResult,
  GitWorktreeListResult,
  GitWorktreeMutationIssue,
  GitWorktreePruneResult,
  GitWorktreeRemoveResult,
  GitWorktreeVerifyResult,
  GitPushResult,
} from "@zcode/shared";
import { createServiceLogger } from "#src/logger/serviceLogger.js";
import {
  DEFAULT_GIT_COMMAND_TIMEOUT_MS,
  DEFAULT_GIT_DIFF_BYTES,
  DEFAULT_GIT_DIFF_TIMEOUT_MS,
  DEFAULT_GIT_OUTPUT_BYTES,
  DEFAULT_GIT_PUSH_OUTPUT_BYTES,
  DEFAULT_GIT_PUSH_TIMEOUT_MS,
  getGitCommandEnv,
  getGitNullDevicePath,
  normalizeGitPath,
  normalizeWorkspaceInRepoPath,
} from "../config.js";
import {
  createGitCommandProvider,
  type GitCommandExecutionResult,
  type GitCommandProvider,
} from "../providers/gitCommandProvider.js";
import {
  buildUntrackedTextDiffResult,
  buildUntrackedStats,
  ensureGitCommandSucceeded,
  ensureRepositoryAvailable,
  fileExists,
  inferKindFromNumstat,
  isMissingWorkingDirectoryResult,
  isNotRepositoryResult,
  normalizeInputPath,
  parseGitBranchMutationIssues,
  parseGitConfigValue,
  parseGitWorktreeIssues,
  parseNumstat,
  parseStatusPorcelain,
  parseWorktreeListPorcelain,
  toInvalidBranchNameIssue,
  toInvalidWorktreeBranchNameIssue,
  toDiffResult,
} from "./gitCliHelpers.js";
import {
  createEmptySummary,
  type GitBranchComparisonChange,
  type GitBranchComparisonSnapshot,
  type GitCliRepo,
  type GitCommitGraphSnapshot,
  type GitResolvedRepository,
  type GitStatusSnapshot,
} from "./gitCliTypes.js";

export type {
  GitBranchComparisonChange,
  GitBranchComparisonSnapshot,
  GitCliRepo,
  GitLineStat,
  GitResolvedRepository,
  GitStatusEntry,
  GitStatusSnapshot,
} from "./gitCliTypes.js";

function toUnavailableDiff(path: string, summary: string): GitDiffResult {
  return {
    path,
    availability: "unavailable",
    patch: null,
    beforeContent: null,
    afterContent: null,
    summary,
  };
}

interface GitDiffContents {
  beforeContent: string;
  afterContent: string;
}

function toCompleteDiffContents(
  beforeContent: string | null,
  afterContent: string | null,
): GitDiffContents | null {
  // If either side of a full diff fails to load and is replaced with an empty string, the UI mistakes “unreadable” for
  // “empty file” and renders the whole file as added or deleted. The pair of full contents must either both succeed or both fall back.
  if (beforeContent === null || afterContent === null) {
    return null;
  }

  return { beforeContent, afterContent };
}

const GIT_OPERATION_MARKERS = [
  "MERGE_HEAD",
  "CHERRY_PICK_HEAD",
  "REVERT_HEAD",
  "REBASE_HEAD",
  "rebase-merge",
  "rebase-apply",
  "BISECT_LOG",
] as const;

const DEFAULT_GIT_GRAPH_MAX_COUNT = 100;
const MAX_GIT_GRAPH_MAX_COUNT = 200;
const GIT_GRAPH_RECORD_SEPARATOR = "\x1e";
const GIT_GRAPH_FIELD_SEPARATOR = "\x00";
const log = createServiceLogger("git-repo");
const execFileAsync = promisify(execFile);
// branch-merge-status routinely lands on unknown (no origin/HEAD, ref missing
// locally); a warn about a real command failure must fire once per cause, not
// on every sidebar refresh.
const branchMergeStatusWarnedKeys = new Set<string>();

function warnBranchMergeStatusOnce(workspacePath: string, cause: string, detail: unknown): void {
  const key = `${workspacePath}:${cause}`;
  if (branchMergeStatusWarnedKeys.has(key)) {
    return;
  }
  branchMergeStatusWarnedKeys.add(key);
  log.warn(undefined, "branch-merge-status git probe failed", {
    workspacePath,
    cause,
    detail,
  });
}

function normalizeWatchPath(path: string): string {
  const trimmed = path.trim();
  if (trimmed === "/" || /^[A-Za-z]:[\\/]?$/.test(trimmed)) {
    return trimmed;
  }

  let end = trimmed.length;
  while (end > 0 && (trimmed[end - 1] === "/" || trimmed[end - 1] === "\\")) {
    end -= 1;
  }
  return trimmed.slice(0, end);
}

function addAutoRefreshWatchPath(
  paths: GitResolvedRepository["autoRefreshWatchPaths"],
  path: string,
  recursive: boolean,
): void {
  const normalizedPath = normalizeWatchPath(path);
  if (!normalizedPath || paths.some((entry) => entry.path === normalizedPath)) {
    return;
  }

  paths.push({
    path: normalizedPath,
    recursive,
  });
}

function buildAutoRefreshWatchPaths(params: {
  workspacePath: string;
  absoluteGitDir: string;
  gitCommonDir: string;
}): GitResolvedRepository["autoRefreshWatchPaths"] {
  const paths: GitResolvedRepository["autoRefreshWatchPaths"] = [];
  // Recursive fs.watch on workspacePath allocates a watcher for the entire workspace on Linux;
  // slow mounts or large generated directories can block the workspace Host. The UI chooses workspace-content watchers based on the Host platform;
  // this service exposes only the Git metadata boundary.

  // Git metadata may be outside repoRoot in a linked worktree or separate git-dir.
  // The UI knows only the workspace path and cannot infer the `.git` layout; use the directory resolved by Git itself as the refresh boundary.
  addAutoRefreshWatchPath(paths, params.absoluteGitDir, true);
  const resolvedCommonDir = params.gitCommonDir
    ? isAbsolute(params.gitCommonDir)
      ? params.gitCommonDir
      : // A relative result from `git rev-parse --git-common-dir` is resolved against the command cwd,
        // For a subdirectory workspace, using repoRoot here could resolve `/root` + `../.git` to `/.git`.
        resolve(params.workspacePath, params.gitCommonDir)
    : params.absoluteGitDir;
  addAutoRefreshWatchPath(paths, resolvedCommonDir, true);

  return paths;
}

function isPreviewableText(content: string): boolean {
  return !content.includes("\0");
}

async function readWorkingTreePreviewContent(absolutePath: string): Promise<string | null> {
  try {
    // lstat: a symlink must not preview the destination file, git stores the link target instead.
    const fileStat = await lstat(absolutePath);
    if (!fileStat.isFile() || fileStat.size > DEFAULT_GIT_DIFF_BYTES) {
      return null;
    }

    const content = await readFile(absolutePath, "utf-8");
    return isPreviewableText(content) ? content : null;
  } catch {
    // File deletion and atomic-save windows can both make stat/readFile fail; do not infer a valid empty file.
    return null;
  }
}

async function readGitBlobPreviewContent({
  commandProvider,
  repoRoot,
  ref,
  repoRelativePath,
}: {
  commandProvider: GitCommandProvider;
  repoRoot: string;
  ref: string;
  repoRelativePath: string;
}): Promise<string | null> {
  const result = await commandProvider.run({
    cwd: repoRoot,
    args: ["show", `${ref}:${repoRelativePath}`],
    timeoutMs: DEFAULT_GIT_DIFF_TIMEOUT_MS,
    maxOutputBytes: DEFAULT_GIT_DIFF_BYTES,
  });

  if (
    result.timedOut ||
    result.outputTruncated ||
    result.exitCode !== 0 ||
    !isPreviewableText(result.stdout)
  ) {
    return null;
  }

  return result.stdout;
}

// Comparison base for the Review "branch" source: merge-base with the upstream, else HEAD,
// else the empty tree when HEAD is unborn. The working tree is diffed against it, so
// uncommitted changes are part of the branch statistics.
async function resolveBranchComparisonBase(
  commandProvider: GitCommandProvider,
  repoRoot: string,
  trackingBranchName: string | null,
): Promise<string> {
  if (!trackingBranchName) {
    const head = await commandProvider.run({
      cwd: repoRoot,
      args: ["rev-parse", "--verify", "--quiet", "HEAD"],
    });
    ensureGitCommandSucceeded("git rev-parse HEAD", head, [0, 1]);
    if (head.exitCode === 0) {
      return head.stdout.trim();
    }
    const emptyTree = await commandProvider.run({
      cwd: repoRoot,
      args: ["hash-object", "-t", "tree", getGitNullDevicePath()],
    });
    ensureGitCommandSucceeded("git hash-object empty tree", emptyTree);
    return emptyTree.stdout.trim();
  }

  const mergeBase = await commandProvider.run({
    cwd: repoRoot,
    args: ["merge-base", trackingBranchName, "HEAD"],
    timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
    maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
  });
  ensureGitCommandSucceeded("git merge-base upstream HEAD", mergeBase);
  return mergeBase.stdout.trim();
}

// The command provider decodes stdout as UTF-8, which corrupts non-UTF-8 blobs; the temp copy
// must hold the exact blob bytes, so this reads them directly (raw `cat-file blob`, no filters).
async function readGitBlobBytes(
  commandProvider: GitCommandProvider,
  repoRoot: string,
  ref: string,
  path: string,
): Promise<Buffer> {
  const gitBinary = await commandProvider.resolveGitBinary();
  if (!gitBinary) {
    throw new Error("Git binary is not available.");
  }
  const { stdout } = await execFileAsync(
    gitBinary,
    ["-c", "core.fsmonitor=", "cat-file", "blob", `${ref}:${path}`],
    {
      cwd: repoRoot,
      env: getGitCommandEnv(),
      encoding: "buffer",
      maxBuffer: DEFAULT_GIT_DIFF_BYTES,
      timeout: DEFAULT_GIT_DIFF_TIMEOUT_MS,
    },
  );
  return stdout;
}

// An untracked path that exists in the base shows up as deleted in `git diff <base>`; compare the
// working file with a temp copy of the base content instead.
async function compareRestoredBranchFile(
  commandProvider: GitCommandProvider,
  repoRoot: string,
  absolutePath: string,
  base: string,
  repoRelativePath: string,
  numstat: boolean,
): Promise<GitCommandExecutionResult> {
  const tempDir = await mkdtemp(join(tmpdir(), "git-branch-diff-"));
  try {
    const beforePath = join(tempDir, "before");
    await writeFile(
      beforePath,
      await readGitBlobBytes(commandProvider, repoRoot, base, repoRelativePath),
    );
    return await commandProvider.run({
      cwd: repoRoot,
      args: [
        "diff",
        "--no-index",
        ...(numstat ? ["--numstat", "-z"] : ["--no-color", "--binary"]),
        "--",
        beforePath,
        absolutePath,
      ],
      timeoutMs: DEFAULT_GIT_DIFF_TIMEOUT_MS,
      maxOutputBytes: DEFAULT_GIT_DIFF_BYTES,
    });
  } finally {
    await rm(tempDir, { recursive: true, force: true });
  }
}

async function readStagedDiffContents({
  commandProvider,
  repoRoot,
  repoRelativePath,
}: {
  commandProvider: GitCommandProvider;
  repoRoot: string;
  repoRelativePath: string;
}): Promise<GitDiffContents | null> {
  const beforeContent = await readGitBlobPreviewContent({
    commandProvider,
    repoRoot,
    ref: "HEAD",
    repoRelativePath,
  });
  const afterContent = await readGitBlobPreviewContent({
    commandProvider,
    repoRoot,
    ref: "",
    repoRelativePath,
  });

  return toCompleteDiffContents(beforeContent, afterContent);
}

async function readUnstagedDiffContents({
  absolutePath,
  commandProvider,
  repoRoot,
  repoRelativePath,
}: {
  absolutePath: string;
  commandProvider: GitCommandProvider;
  repoRoot: string;
  repoRelativePath: string;
}): Promise<GitDiffContents | null> {
  const beforeContent = await readGitBlobPreviewContent({
    commandProvider,
    repoRoot,
    ref: "",
    repoRelativePath,
  });
  const afterContent = await readWorkingTreePreviewContent(absolutePath);

  return toCompleteDiffContents(beforeContent, afterContent);
}

function withDiffContents(diff: GitDiffResult, contents: GitDiffContents | null): GitDiffResult {
  if (diff.availability !== "patch") {
    return diff;
  }

  if (!contents) {
    // Once the Git patch has been generated successfully, a full-text preview failure should only disable MultiFileDiff, not discard the valid patch.
    return diff;
  }

  return {
    ...diff,
    beforeContent: contents.beforeContent,
    afterContent: contents.afterContent,
  };
}

function toBranchMutationFailure(params: {
  action: GitBranchMutationAction;
  branchName: string | null;
  created?: boolean;
  summary: GitStatusSnapshot["summary"];
  issues: GitBranchMutationIssue[];
}): GitBranchMutationResult {
  return {
    ok: false,
    action: params.action,
    branchName: params.branchName,
    didChange: false,
    created: params.created ?? false,
    summary: params.summary,
    issues: params.issues,
  };
}

function toBranchMutationSuccess(params: {
  action: GitBranchMutationAction;
  branchName: string;
  didChange: boolean;
  created: boolean;
  summary: GitStatusSnapshot["summary"];
}): GitBranchMutationResult {
  return {
    ok: true,
    action: params.action,
    branchName: params.branchName,
    didChange: params.didChange,
    created: params.created,
    summary: params.summary,
    issues: [],
  };
}

function toWorktreeMutationFailure(issues: GitWorktreeMutationIssue[]): GitWorktreeCreateResult {
  return {
    ok: false,
    worktreePath: null,
    branchName: null,
    issues,
  };
}

function toGitUnavailableWorktreeIssue(): GitWorktreeMutationIssue {
  return {
    code: "git-unavailable",
    message: "Git binary is not available in the current environment.",
  };
}

function toNotARepositoryWorktreeIssue(): GitWorktreeMutationIssue {
  return {
    code: "not-a-repository",
    message: "Workspace is not inside a Git repository.",
  };
}

function parseWorktreeRemoveIssues(result: GitCommandExecutionResult): GitWorktreeMutationIssue[] {
  const detail = result.stderr.trim() || result.stdout.trim() || null;
  const normalizedDetail = detail?.toLowerCase() ?? "";

  // Decide by Git's actual stderr wording, same principle as parseGitWorktreeIssues.
  if (normalizedDetail.includes("contains modified or untracked files")) {
    return [
      {
        code: "worktree-dirty",
        message: "Worktree contains modified or untracked files.",
        detail,
      },
    ];
  }
  if (normalizedDetail.includes("locked working tree") || normalizedDetail.includes("is locked")) {
    return [
      {
        code: "worktree-locked",
        message: "Worktree is locked.",
        detail,
      },
    ];
  }
  return parseGitWorktreeIssues(result);
}

function countNonEmptyLines(output: string): number {
  return output
    .replace(/\r\n/g, "\n")
    .split("\n")
    .filter((line) => line.trim().length > 0).length;
}

function toComparableWorktreePath(path: string): string {
  const normalized = normalizeGitPath(path);
  let end = normalized.length;
  while (end > 0 && normalized[end - 1] === "/") {
    end -= 1;
  }
  const comparable = end > 0 ? normalized.slice(0, end) : "/";
  return process.platform === "win32" ? comparable.toLocaleLowerCase("en-US") : comparable;
}

async function resolveComparableWorktreePath(path: string): Promise<string> {
  if (!isAbsolute(path)) {
    throw new Error("Worktree path identity requires an absolute path");
  }
  const absolutePath = resolve(path);
  try {
    return toComparableWorktreePath(await realpath(absolutePath));
  } catch (error) {
    if (
      error instanceof Error &&
      "code" in error &&
      (error.code === "ENOENT" || error.code === "ENOTDIR")
    ) {
      return toComparableWorktreePath(absolutePath);
    }
    throw error;
  }
}

const WORKTREES_DIRECTORY_NAME = ".worktrees";
const WORKTREES_EXCLUDE_PATTERN = `${WORKTREES_DIRECTORY_NAME}/`;
// Writes to one exclude file are chained: two creations in the same repository must not both
// observe the line as missing and append it twice.
const worktreeExcludeWriteChains = new Map<string, Promise<unknown>>();

async function isInsideWorktreesDirectory(repoRoot: string, targetPath: string): Promise<boolean> {
  const worktreesDirectory = join(
    await resolveComparableWorktreePath(repoRoot),
    WORKTREES_DIRECTORY_NAME,
  );
  const targetIdentity = await resolveComparableWorktreePath(targetPath);
  const relativePath = relative(worktreesDirectory, targetIdentity);
  // The `.worktrees` directory itself is not a worktree inside it.
  return (
    relativePath.length > 0 &&
    !isAbsolute(relativePath) &&
    relativePath !== ".." &&
    !relativePath.startsWith(`..${sep}`)
  );
}

async function appendWorktreeExcludeLine(excludePath: string): Promise<void> {
  const previous = worktreeExcludeWriteChains.get(excludePath) ?? Promise.resolve();
  const current = previous.then(async () => {
    await mkdir(dirname(excludePath), { recursive: true });
    let existing = "";
    try {
      existing = await readFile(excludePath, "utf-8");
    } catch (error) {
      if (!(error instanceof Error && "code" in error && error.code === "ENOENT")) {
        throw error;
      }
    }
    if (existing.split("\n").some((line) => line.trim() === WORKTREES_EXCLUDE_PATTERN)) {
      return;
    }
    // Append only: existing bytes are never rewritten. A file without a trailing newline gets
    // one first, otherwise the new pattern would be glued onto its last line.
    const eol = existing.includes("\r\n") ? "\r\n" : "\n";
    const prefix = existing.length > 0 && !existing.endsWith("\n") ? eol : "";
    await appendFile(excludePath, `${prefix}${WORKTREES_EXCLUDE_PATTERN}${eol}`, "utf-8");
  });
  const settled = current.catch(() => undefined);
  worktreeExcludeWriteChains.set(excludePath, settled);
  // Drop the entry once nothing newer is queued behind it, so the map does not grow per repository.
  void settled.then(() => {
    if (worktreeExcludeWriteChains.get(excludePath) === settled) {
      worktreeExcludeWriteChains.delete(excludePath);
    }
  });
  await current;
}

function parseBranchRefRecords(stdout: string, currentBranchName: string | null): GitLocalBranch[] {
  return stdout
    .replace(/\r\n/g, "\n")
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line): GitLocalBranch | null => {
      const [name, upstreamName, commitHash, commitTimestamp] = line.split("\0");
      if (!name) {
        return null;
      }

      const timestampSeconds = commitTimestamp ? Number.parseInt(commitTimestamp, 10) : Number.NaN;
      return {
        name,
        isCurrent: name === currentBranchName,
        upstreamName: upstreamName || null,
        commitHash: commitHash || null,
        commitTimestampMs: Number.isNaN(timestampSeconds) ? null : timestampSeconds * 1000,
      };
    })
    .filter((branch): branch is GitLocalBranch => Boolean(branch))
    .sort((left, right) => {
      if (left.isCurrent !== right.isCurrent) {
        return left.isCurrent ? -1 : 1;
      }

      const leftTimestamp = left.commitTimestampMs ?? Number.NEGATIVE_INFINITY;
      const rightTimestamp = right.commitTimestampMs ?? Number.NEGATIVE_INFINITY;
      if (leftTimestamp !== rightTimestamp) {
        return rightTimestamp - leftTimestamp;
      }

      return left.name.localeCompare(right.name);
    });
}

function normalizeGitGraphMaxCount(maxCount: number | undefined): number {
  if (typeof maxCount !== "number" || !Number.isFinite(maxCount)) {
    return DEFAULT_GIT_GRAPH_MAX_COUNT;
  }

  return Math.min(MAX_GIT_GRAPH_MAX_COUNT, Math.max(1, Math.floor(maxCount)));
}

function normalizeGitGraphSkip(skip: number | undefined): number {
  if (typeof skip !== "number" || !Number.isFinite(skip)) {
    return 0;
  }

  return Math.max(0, Math.floor(skip));
}

function addGitGraphRef(refs: GitCommitGraphRef[], ref: GitCommitGraphRef): void {
  if (refs.some((candidate) => candidate.kind === ref.kind && candidate.name === ref.name)) {
    return;
  }

  refs.push(ref);
}

function parseGitGraphDecorationRef(rawRef: string): GitCommitGraphRef | null {
  const ref = rawRef.trim();
  if (!ref) {
    return null;
  }

  if (ref === "HEAD") {
    return { name: "HEAD", kind: "head" };
  }

  const tagPrefix = "tag: ";
  if (ref.startsWith(tagPrefix)) {
    const tagRef = ref.slice(tagPrefix.length).trim();
    const name = tagRef.startsWith("refs/tags/") ? tagRef.slice("refs/tags/".length) : tagRef;
    return name ? { name, kind: "tag" } : null;
  }

  if (ref.startsWith("refs/heads/")) {
    const name = ref.slice("refs/heads/".length);
    return name ? { name, kind: "branch" } : null;
  }

  if (ref.startsWith("refs/remotes/")) {
    const name = ref.slice("refs/remotes/".length);
    return name ? { name, kind: "remote" } : null;
  }

  if (ref.startsWith("refs/tags/")) {
    const name = ref.slice("refs/tags/".length);
    return name ? { name, kind: "tag" } : null;
  }

  return { name: ref, kind: ref.includes("/") ? "remote" : "branch" };
}

function parseGitGraphRefs(rawDecorations: string): GitCommitGraphRef[] {
  const refs: GitCommitGraphRef[] = [];
  for (const rawDecoration of rawDecorations.split(",")) {
    const decoration = rawDecoration.trim();
    if (!decoration) {
      continue;
    }

    const headPointer = "HEAD -> ";
    if (decoration.startsWith(headPointer)) {
      addGitGraphRef(refs, { name: "HEAD", kind: "head" });
      const pointedRef = parseGitGraphDecorationRef(decoration.slice(headPointer.length));
      if (pointedRef) {
        addGitGraphRef(refs, pointedRef);
      }
      continue;
    }

    const parsedRef = parseGitGraphDecorationRef(decoration);
    if (parsedRef) {
      addGitGraphRef(refs, parsedRef);
    }
  }

  return refs;
}

function parseGitGraphRecords(stdout: string): GitCommitGraphCommit[] {
  return stdout
    .split(GIT_GRAPH_RECORD_SEPARATOR)
    .map((record) => record.trim())
    .filter((record) => record.length > 0)
    .map((record): GitCommitGraphCommit | null => {
      const [hash, parents, authorName, authoredAtSeconds, subject, decorations] =
        record.split(GIT_GRAPH_FIELD_SEPARATOR);
      if (!hash) {
        return null;
      }

      const timestampSeconds = authoredAtSeconds
        ? Number.parseInt(authoredAtSeconds, 10)
        : Number.NaN;
      return {
        hash,
        parents: parents ? parents.split(" ").filter(Boolean) : [],
        refs: parseGitGraphRefs(decorations ?? ""),
        subject: subject ?? "",
        authorName: authorName || null,
        authoredAtMs: Number.isNaN(timestampSeconds) ? null : timestampSeconds * 1000,
      };
    })
    .filter((commit): commit is GitCommitGraphCommit => Boolean(commit));
}

function parseTrackingRemoteName(trackingBranchName: string | null): string | null {
  const remoteName = trackingBranchName?.split("/")[0]?.trim() ?? "";
  return remoteName.length > 0 ? remoteName : null;
}

function parseRemoteList(stdout: string): string[] {
  return stdout
    .replace(/\r\n/g, "\n")
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

interface GitRepositoryRemoteEntry {
  name: string;
  url: string;
}

function parseRemoteVerboseList(stdout: string): GitRepositoryRemoteEntry[] {
  const urlByName = new Map<string, string>();
  for (const line of stdout.replace(/\r\n/g, "\n").split("\n")) {
    const match = line.trim().match(/^(\S+)\t(\S+)\s+\((fetch|push)\)(?:\s+\[[^\]\r\n]*\])?$/);
    if (!match) continue;
    const [, name, url, direction] = match;
    if (name === undefined || url === undefined || direction === undefined) continue;
    if (direction === "fetch" || !urlByName.has(name)) urlByName.set(name, url);
  }
  return [...urlByName.entries()]
    .map(([name, url]) => ({ name, url }))
    .sort((a, b) => {
      if (a.name === "origin") return -1;
      if (b.name === "origin") return 1;
      return a.name.localeCompare(b.name);
    });
}

interface GitIndexEntry {
  mode: string;
  objectHash: string;
  stage: string;
  path: string;
}

function parseGitIndexEntries(stdout: string): GitIndexEntry[] {
  return stdout
    .split("\0")
    .filter((record) => record.length > 0)
    .map((record) => {
      const tabIndex = record.indexOf("\t");
      if (tabIndex < 0) {
        throw new Error("Failed to parse staged Git index entry.");
      }

      const [mode, objectHash, stage] = record.slice(0, tabIndex).trim().split(/\s+/);
      const path = normalizeGitPath(record.slice(tabIndex + 1));
      if (!mode || !objectHash || !stage || !path) {
        throw new Error("Failed to parse staged Git index entry.");
      }

      return { mode, objectHash, stage, path };
    });
}

export function createGitCliRepo(options?: { commandProvider?: GitCommandProvider }): GitCliRepo {
  const commandProvider = options?.commandProvider ?? createGitCommandProvider();
  const repositoryResolutionRequests = new Map<string, Promise<GitResolvedRepository>>();
  const workspaceRepositoryInfoRequests = new Map<string, Promise<GitWorkspaceRepositoryInfo>>();
  const statusRequests = new Map<string, Promise<GitStatusSnapshot>>();
  const collapsedUntrackedRepoRoots = new Set<string>();

  function executeGitStatus(resolution: GitResolvedRepository, untrackedMode: "all" | "normal") {
    return commandProvider.run({
      cwd: resolution.repoRoot,
      args: ["status", "--porcelain=v2", "--branch", `--untracked-files=${untrackedMode}`, "-z"],
      timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
    });
  }

  async function runGitStatus(resolution: GitResolvedRepository) {
    const useCollapsedUntracked = collapsedUntrackedRepoRoots.has(resolution.repoRoot);
    const result = await executeGitStatus(resolution, useCollapsedUntracked ? "normal" : "all");
    if (useCollapsedUntracked || !result.outputTruncated) {
      return result;
    }

    // Per-file untracked status in large repositories may exceed the output limit; raising the limit directly would make later line-count aggregation
    // read tens of thousands of files concurrently. After the first overflow, remember directory-collapsed mode by repoRoot to preserve useful Git
    // summaries and change entry points, while avoiding a detailed command that is certain to fail on every automatic refresh.
    collapsedUntrackedRepoRoots.add(resolution.repoRoot);
    log.warn(
      undefined,
      `git status detailed output exceeded limit; collapsing untracked directories repoRoot=${resolution.repoRoot}`,
    );
    return await executeGitStatus(resolution, "normal");
  }

  function reuseInFlightRequest<T>(
    requests: Map<string, Promise<T>>,
    key: string,
    factory: () => Promise<T>,
  ): Promise<T> {
    const existing = requests.get(key);
    if (existing) {
      return existing;
    }

    const request = factory();
    requests.set(key, request);
    const cleanup = () => {
      if (requests.get(key) === request) {
        requests.delete(key);
      }
    };
    void request.then(cleanup, cleanup);
    return request;
  }

  function invalidate(workspacePath: string): void {
    repositoryResolutionRequests.delete(workspacePath);
    workspaceRepositoryInfoRequests.delete(workspacePath);
    statusRequests.delete(workspacePath);
  }

  async function validateBranchName(
    resolution: GitResolvedRepository,
    branchName: string,
  ): Promise<GitBranchMutationIssue | null> {
    const result = await commandProvider.run({
      cwd: resolution.repoRoot,
      args: ["check-ref-format", "--branch", branchName],
      timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
    });
    if (result.timedOut || result.outputTruncated) {
      ensureGitCommandSucceeded("git check-ref-format --branch", result);
    }

    return result.exitCode === 0 ? null : toInvalidBranchNameIssue(result.stderr);
  }

  async function localBranchExists(
    resolution: GitResolvedRepository,
    branchName: string,
  ): Promise<boolean> {
    const result = await commandProvider.run({
      cwd: resolution.repoRoot,
      args: ["show-ref", "--verify", "--quiet", `refs/heads/${branchName}`],
      timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
    });
    if (result.timedOut || result.outputTruncated) {
      ensureGitCommandSucceeded("git show-ref --verify", result);
    }

    // Exit code 1 means the ref is missing; any other unexpected failure falls through to
    // "does not exist" so the subsequent `worktree add` surfaces the real Git error.
    return result.exitCode === 0;
  }

  async function resolveInfoExcludePath(resolution: GitResolvedRepository): Promise<string> {
    // `--git-path` maps into the common Git dir, so linked worktrees and separate git-dirs share
    // the main checkout's exclude file. Do not assume `<repoRoot>/.git` is a directory.
    const result = await commandProvider.run({
      cwd: resolution.repoRoot,
      args: ["rev-parse", "--git-path", "info/exclude"],
      timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
    });
    ensureGitCommandSucceeded("git rev-parse --git-path", result);
    const excludePath = result.stdout.replace(/\r\n/g, "\n").split("\n")[0]?.trim() ?? "";
    if (excludePath.length === 0) {
      throw new Error("Git did not report an exclude path");
    }
    return isAbsolute(excludePath) ? excludePath : resolve(resolution.repoRoot, excludePath);
  }

  /**
   * Git creates the branch ref before it creates the worktree directory, so a failed
   * `worktree add -b` (e.g. EACCES on the target parent) leaves a half-created branch behind.
   * Ownership is inferred from the ref itself: a branch this call created still points at the
   * start point, so a ref that moved (another creator already committed on it) is left alone,
   * and the delete is a compare-and-delete on the observed tip. Unlike `branch -d` this does not
   * require the branch to be merged. Rollback is best-effort: it logs and never replaces the
   * original worktree failure.
   */
  async function rollbackCreatedWorktreeBranch(
    resolution: GitResolvedRepository,
    branchName: string,
    startPoint: string,
  ): Promise<void> {
    try {
      const branchRef = `refs/heads/${branchName}`;
      const resolveCommit = async (ref: string): Promise<string | null> => {
        const probe = await commandProvider.run({
          cwd: resolution.repoRoot,
          args: ["rev-parse", "--verify", "--quiet", `${ref}^{commit}`],
          timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        });
        return probe.exitCode === 0 ? probe.stdout.trim() || null : null;
      };
      const branchTip = await resolveCommit(branchRef);
      if (!branchTip) {
        return;
      }
      if (branchTip !== (await resolveCommit(startPoint))) {
        log.warn(
          undefined,
          "worktree branch rollback skipped: branch no longer at its start point",
          {
            workspacePath: resolution.workspacePath,
            branchName,
          },
        );
        return;
      }
      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: ["update-ref", "-d", branchRef, branchTip],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      });
      if (result.timedOut || result.outputTruncated || result.exitCode !== 0) {
        log.warn(undefined, "worktree branch rollback did not complete", {
          workspacePath: resolution.workspacePath,
          branchName,
          exitCode: result.exitCode,
          stderr: result.stderr.trim(),
        });
      }
    } catch (error) {
      log.warn(undefined, "worktree branch rollback threw", {
        workspacePath: resolution.workspacePath,
        branchName,
        cause: error instanceof Error ? error.message : String(error),
      });
    }
  }

  async function hasOperationInProgress(resolution: GitResolvedRepository): Promise<boolean> {
    // Error messages for in-progress merge/rebase/cherry-pick operations vary across Git versions;
    // use a lightweight git-dir marker probe first so the caller gets a more stable blocking reason.
    const gitPathResult = await commandProvider.run({
      cwd: resolution.repoRoot,
      args: ["rev-parse", ...GIT_OPERATION_MARKERS.flatMap((marker) => ["--git-path", marker])],
      timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
    });
    ensureGitCommandSucceeded("git rev-parse --git-path", gitPathResult);

    const candidatePaths = gitPathResult.stdout
      .replace(/\r\n/g, "\n")
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line.length > 0)
      .map((line) => (isAbsolute(line) ? line : resolve(resolution.repoRoot, line)));

    const markerExists = await Promise.all(candidatePaths.map((path) => fileExists(path)));
    return markerExists.some(Boolean);
  }

  async function readOptionalGitConfig(
    resolution: GitResolvedRepository,
    key: string,
  ): Promise<string | null> {
    const result = await commandProvider.run({
      cwd: resolution.repoRoot,
      args: ["config", "--get", key],
      timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
    });
    if (result.timedOut || result.outputTruncated) {
      ensureGitCommandSucceeded(`git config --get ${key}`, result);
    }

    if (result.exitCode === 0) {
      const value = result.stdout.trim();
      return value.length > 0 ? value : null;
    }

    if (result.exitCode === 1) {
      return null;
    }

    ensureGitCommandSucceeded(`git config --get ${key}`, result);
    return null;
  }

  async function listRemotes(resolution: GitResolvedRepository): Promise<string[]> {
    const result = await commandProvider.run({
      cwd: resolution.repoRoot,
      args: ["remote"],
      timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
    });
    ensureGitCommandSucceeded("git remote", result);
    return parseRemoteList(result.stdout);
  }

  async function listRepositoryRemoteEntries(
    resolution: GitResolvedRepository,
  ): Promise<GitRepositoryRemoteEntry[]> {
    const result = await commandProvider.run({
      cwd: resolution.repoRoot,
      args: ["remote", "-v"],
      timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
    });
    ensureGitCommandSucceeded("git remote -v", result);
    return parseRemoteVerboseList(result.stdout);
  }

  async function resolvePushRemote(status: GitStatusSnapshot): Promise<string> {
    const resolution = ensureRepositoryAvailable(status.resolution, "push changes");
    const branchName = status.summary.branchName?.trim() ?? "";
    if (branchName.length === 0) {
      throw new Error("Cannot resolve a Git push remote without a current branch.");
    }

    const branchRemote = await readOptionalGitConfig(resolution, `branch.${branchName}.remote`);
    if (branchRemote) {
      return branchRemote;
    }

    const pushDefaultRemote = await readOptionalGitConfig(resolution, "remote.pushDefault");
    if (pushDefaultRemote) {
      return pushDefaultRemote;
    }

    const remotes = await listRemotes(resolution);
    if (remotes.includes("origin")) {
      return "origin";
    }

    if (remotes.length === 1) {
      return remotes[0]!;
    }

    if (remotes.length === 0) {
      throw new Error("No Git remote is configured for the current repository.");
    }

    throw new Error(
      "Multiple Git remotes are configured. Configure branch.<name>.remote or remote.pushDefault first.",
    );
  }

  return {
    invalidate,

    async resolveRepository(workspacePath: string): Promise<GitResolvedRepository> {
      // During startup, summary/changes/branch/identity are read concurrently for the same workspace;
      // reuse the in-flight repository resolution to avoid running `git rev-parse` multiple times in one refresh.
      return await reuseInFlightRequest(repositoryResolutionRequests, workspacePath, async () => {
        const gitBinary = await commandProvider.resolveGitBinary();
        if (!gitBinary) {
          return {
            workspacePath,
            repoRoot: workspacePath,
            workspaceInRepoPath: ".",
            autoRefreshWatchPaths: [],
            isGitAvailable: false,
            isRepository: false,
          };
        }

        const result = await commandProvider.run({
          cwd: workspacePath,
          args: [
            "rev-parse",
            "--show-toplevel",
            "--show-prefix",
            "--absolute-git-dir",
            "--git-common-dir",
          ],
          timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        });
        if (result.exitCode !== 0) {
          // During tests/window switches, the workspace directory may be removed while requests are in flight (for example, temporary directory cleanup).
          // Previously this threw directly; if the caller was fire-and-forget, it produced an unhandled rejection
          // and could make Vitest time out. A missing directory is not a “Git protocol failure”; degrade to “repository currently unavailable.”
          if (isMissingWorkingDirectoryResult(result)) {
            return {
              workspacePath,
              repoRoot: workspacePath,
              workspaceInRepoPath: ".",
              autoRefreshWatchPaths: [],
              isGitAvailable: true,
              isRepository: false,
            };
          }

          if (isNotRepositoryResult(result)) {
            return {
              workspacePath,
              repoRoot: workspacePath,
              workspaceInRepoPath: ".",
              autoRefreshWatchPaths: [],
              isGitAvailable: true,
              isRepository: false,
            };
          }

          ensureGitCommandSucceeded("git rev-parse", result);
        }

        const lines = result.stdout.replace(/\r\n/g, "\n").split("\n");
        const repoRoot = lines[0]?.trim();
        if (!repoRoot) {
          throw new Error("Failed to resolve Git repository root");
        }

        return {
          workspacePath,
          repoRoot,
          workspaceInRepoPath: normalizeWorkspaceInRepoPath(lines[1] ?? ""),
          autoRefreshWatchPaths: buildAutoRefreshWatchPaths({
            workspacePath,
            absoluteGitDir: lines[2]?.trim() ?? "",
            gitCommonDir: lines[3]?.trim() ?? "",
          }),
          isGitAvailable: true,
          isRepository: true,
        };
      });
    },

    async getWorkspaceRepositoryInfo(workspacePath: string): Promise<GitWorkspaceRepositoryInfo> {
      return await reuseInFlightRequest(
        workspaceRepositoryInfoRequests,
        workspacePath,
        async () => {
          const resolution = await this.resolveRepository(workspacePath);
          if (!resolution.isGitAvailable || !resolution.isRepository) {
            return {
              workspacePath,
              kind: "not-repository",
              isGitAvailable: resolution.isGitAvailable,
            };
          }

          const gitEntryPath = resolve(resolution.repoRoot, ".git");
          try {
            const gitEntryStat = await stat(gitEntryPath);
            if (gitEntryStat.isDirectory()) {
              return {
                workspacePath,
                kind: "main-tree",
                isGitAvailable: true,
              };
            }

            if (gitEntryStat.isFile()) {
              const gitEntryContent = await readFile(gitEntryPath, "utf-8");
              const firstLine = gitEntryContent.replace(/\r\n/g, "\n").split("\n")[0]?.trim() ?? "";
              const gitDirPrefix = "gitdir:";
              if (firstLine.startsWith(gitDirPrefix)) {
                const rawGitDir = firstLine.slice(gitDirPrefix.length).trim();
                const resolvedGitDir = rawGitDir
                  ? isAbsolute(rawGitDir)
                    ? rawGitDir
                    : resolve(resolution.repoRoot, rawGitDir)
                  : "";
                const normalizedGitDir = resolvedGitDir ? resolvedGitDir.replace(/\\/g, "/") : "";

                // Important logic: a linked worktree's `.git` file points to
                // `<main-tree>/.git/worktrees/<name>`; classify it as a worktree only when this structure matches.
                // Allow other `.git` file forms (such as submodule/separate-git-dir) as main-tree,
                // because migration filtering is not a hard requirement and should avoid excluding valid records.
                if (normalizedGitDir.includes("/.git/worktrees/")) {
                  return {
                    workspacePath,
                    kind: "linked-worktree",
                    isGitAvailable: true,
                  };
                }
              }
            }
          } catch {
            // Worktree detection here is used only to filter migration candidates and is not a strong consistency prerequisite for core Git features.
            // If `.git` is missing, inaccessible, or uses an unusual layout, fail open and treat it as main-tree
            // to avoid incorrectly filtering out records that could otherwise be migrated.
          }

          return {
            workspacePath,
            kind: "main-tree",
            isGitAvailable: true,
          };
        },
      );
    },

    async getRepositoryRemotes(workspacePath: string): Promise<GitRepositoryRemotesResult> {
      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable || !resolution.isRepository) {
        return {
          workspacePath,
          isGitAvailable: resolution.isGitAvailable,
          isRepository: resolution.isRepository,
          remotes: [],
        };
      }
      return {
        workspacePath,
        isGitAvailable: true,
        isRepository: true,
        remotes: await listRepositoryRemoteEntries(resolution),
      };
    },

    async getStatus(workspacePath: string): Promise<GitStatusSnapshot> {
      // Staged/unstaged/summary/branch comparisons all depend on the same status snapshot;
      // concurrent reuse combines duplicate `status + diff --numstat` calls during one render into a single Git CLI invocation.
      return await reuseInFlightRequest(statusRequests, workspacePath, async () => {
        const resolution = await this.resolveRepository(workspacePath);
        if (!resolution.isGitAvailable || !resolution.isRepository) {
          return {
            resolution,
            summary: createEmptySummary(resolution),
            entries: [],
            stagedStats: new Map(),
            unstagedStats: new Map(),
            untrackedStats: new Map(),
          };
        }

        const [statusResult, stagedStatsResult, unstagedStatsResult] = await Promise.all([
          // Keep per-file untracked status by default; runGitStatus falls back to directory collapsing only after confirming the current repoRoot exceeds the limit.
          runGitStatus(resolution),
          commandProvider.run({
            cwd: resolution.repoRoot,
            args: ["diff", "--cached", "--numstat", "-z", "--find-renames", "--"],
            timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
            maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
          }),
          commandProvider.run({
            cwd: resolution.repoRoot,
            args: ["diff", "--numstat", "-z", "--find-renames", "--"],
            timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
            maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
          }),
        ]);

        ensureGitCommandSucceeded("git status", statusResult);
        ensureGitCommandSucceeded("git diff --cached --numstat", stagedStatsResult);
        ensureGitCommandSucceeded("git diff --numstat", unstagedStatsResult);

        const parsedStatus = parseStatusPorcelain(statusResult.stdout);
        const untrackedStats = await buildUntrackedStats(resolution.repoRoot, parsedStatus.entries);

        return {
          resolution,
          summary: {
            workspacePath: resolution.workspacePath,
            repoRoot: resolution.repoRoot,
            workspaceInRepoPath: resolution.workspaceInRepoPath,
            autoRefreshWatchPaths: resolution.autoRefreshWatchPaths,
            branchName: parsedStatus.branchName,
            trackingBranchName: parsedStatus.trackingBranchName,
            headRefType: parsedStatus.headRefType,
            ahead: parsedStatus.ahead,
            behind: parsedStatus.behind,
            isDirty: parsedStatus.entries.length > 0,
            isGitAvailable: true,
            isRepository: true,
          },
          entries: parsedStatus.entries,
          stagedStats: parseNumstat(stagedStatsResult.stdout),
          unstagedStats: parseNumstat(unstagedStatsResult.stdout),
          untrackedStats,
        };
      });
    },

    async getIgnoredPaths(workspacePath: string, paths: string[]): Promise<string[]> {
      if (paths.length === 0) {
        return [];
      }

      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable || !resolution.isRepository) {
        return [];
      }

      const inputPairs = await Promise.all(
        paths.map(async (path) => {
          try {
            return {
              absolutePath: isAbsolute(path)
                ? path
                : resolve(resolution.workspacePath, path.split("/").join(sep)),
              repoRelativePath: await normalizeInputPath(resolution, path),
            };
          } catch {
            return null;
          }
        }),
      );
      const validInputPairs = inputPairs.filter(
        (pair): pair is { absolutePath: string; repoRelativePath: string } => Boolean(pair),
      );
      if (validInputPairs.length === 0) {
        return [];
      }

      const ignoredResult = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: ["check-ignore", "--", ...validInputPairs.map((pair) => pair.repoRelativePath)],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });

      if (ignoredResult.exitCode === 1) {
        return [];
      }

      ensureGitCommandSucceeded("git check-ignore", ignoredResult);

      const ignoredRepoRelativePaths = new Set(
        ignoredResult.stdout
          // Fix: `git check-ignore -z` can be used only with `--stdin`; paths are passed through argv here,
          // so parse the normal newline output, or the command fails and the file tree never gets ignored status.
          .split(/\r?\n/)
          .filter(Boolean)
          .map((path) => path.replace(/\\/g, "/")),
      );

      return validInputPairs
        .filter((pair) => ignoredRepoRelativePaths.has(pair.repoRelativePath))
        .map((pair) => pair.absolutePath);
    },

    async listLocalBranches(workspacePath: string): Promise<GitLocalBranchListResult> {
      const status = await this.getStatus(workspacePath);
      if (!status.resolution.isGitAvailable || !status.resolution.isRepository) {
        return {
          headRefType: status.summary.headRefType,
          currentBranchName: status.summary.branchName,
          branches: [],
        };
      }

      const result = await commandProvider.run({
        cwd: status.resolution.repoRoot,
        args: [
          "for-each-ref",
          "refs/heads",
          "--format=%(refname:short)%00%(upstream:short)%00%(objectname)%00%(committerdate:unix)",
        ],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      ensureGitCommandSucceeded("git for-each-ref refs/heads", result);

      return {
        headRefType: status.summary.headRefType,
        currentBranchName: status.summary.branchName,
        branches: parseBranchRefRecords(
          result.stdout,
          status.summary.headRefType === "branch" ? status.summary.branchName : null,
        ),
      };
    },

    async listWorktrees(workspacePath: string): Promise<GitWorktreeListResult> {
      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable || !resolution.isRepository) {
        // Mirror listLocalBranches: a non-repository / Git-less workspace is a structured
        // empty result, not an exception, so the UI can render its dedicated empty state.
        return {
          isGitAvailable: resolution.isGitAvailable,
          isRepository: false,
          worktrees: [],
        };
      }

      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: ["worktree", "list", "--porcelain", "-z"],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      ensureGitCommandSucceeded("git worktree list --porcelain -z", result);

      const currentWorktreePath = toComparableWorktreePath(resolution.repoRoot);
      return {
        isGitAvailable: true,
        isRepository: true,
        worktrees: parseWorktreeListPorcelain(result.stdout).map((entry, index) => ({
          ...entry,
          // Git documents the main worktree as always being the first porcelain entry.
          isMain: index === 0,
          // Both paths come from Git's own output (rev-parse / worktree list), so they
          // share one normalization and can be compared without an extra realpath probe.
          isCurrent: toComparableWorktreePath(entry.path) === currentWorktreePath,
        })),
      };
    },

    async resolveWorktreePathIdentities(paths: string[]): Promise<string[]> {
      return await Promise.all(paths.map(resolveComparableWorktreePath));
    },

    async verifyWorktreeUsable(
      _workspacePath: string,
      targetPath: string,
    ): Promise<GitWorktreeVerifyResult> {
      // A stale `git worktree list` registration can outlive a directory removed by hand. Verify
      // the real directory and its Git link before any reuse; read-only (never prunes).
      const normalizedTargetPath = resolve(targetPath);
      const isMissingPathError = (error: unknown) =>
        error instanceof Error &&
        "code" in error &&
        (error.code === "ENOENT" || error.code === "ENOTDIR");
      try {
        const directory = await stat(normalizedTargetPath);
        if (!directory.isDirectory()) {
          return { ok: false, reason: "missing-directory" };
        }
      } catch (error) {
        if (isMissingPathError(error)) return { ok: false, reason: "missing-directory" };
        throw error;
      }
      try {
        // A linked worktree has a `.git` file pointing at the main repository's worktrees
        // directory; a full checkout has a `.git` directory. Either proves the Git binding.
        await stat(join(normalizedTargetPath, ".git"));
      } catch (error) {
        if (isMissingPathError(error)) return { ok: false, reason: "missing-git-link" };
        throw error;
      }
      return { ok: true };
    },

    async ensureWorktreeExclusion(
      workspacePath: string,
      targetPath: string,
    ): Promise<GitWorktreeExcludeResult> {
      // Best-effort: an inside-placement worktree is still usable when its status exclusion cannot
      // be written, so every failure is logged and reported as `{ ok: false }` without throwing.
      try {
        const resolution = await this.resolveRepository(workspacePath);
        if (!resolution.isGitAvailable || !resolution.isRepository) {
          log.warn(undefined, "worktree exclusion skipped: workspace is not a Git repository", {
            workspacePath,
          });
          return { ok: false };
        }
        if (!(await isInsideWorktreesDirectory(resolution.repoRoot, targetPath))) {
          return { ok: true };
        }
        await appendWorktreeExcludeLine(await resolveInfoExcludePath(resolution));
        return { ok: true };
      } catch (error) {
        log.warn(undefined, "worktree exclusion failed; .worktrees/ may show as untracked", {
          workspacePath,
          targetPath,
          cause: error instanceof Error ? error.message : String(error),
        });
        return { ok: false };
      }
    },

    async createWorktree(
      workspacePath: string,
      branchName: string,
      targetPath: string,
      baseBranch?: string,
    ): Promise<GitWorktreeCreateResult> {
      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable) {
        return toWorktreeMutationFailure([
          {
            code: "git-unavailable",
            message: "Git binary is not available in the current environment.",
          },
        ]);
      }

      if (!resolution.isRepository) {
        return toWorktreeMutationFailure([
          {
            code: "not-a-repository",
            message: "Workspace is not inside a Git repository.",
          },
        ]);
      }

      const normalizedBranchName = branchName.trim();
      if (normalizedBranchName.length === 0) {
        return toWorktreeMutationFailure([toInvalidWorktreeBranchNameIssue()]);
      }

      const normalizedTargetPath = targetPath.trim();
      if (normalizedTargetPath.length === 0 || !isAbsolute(normalizedTargetPath)) {
        return toWorktreeMutationFailure([
          {
            code: "target-path-invalid",
            message: "Target path must be a non-empty absolute path.",
          },
        ]);
      }

      const invalidBranchIssue = await validateBranchName(resolution, normalizedBranchName);
      if (invalidBranchIssue) {
        return toWorktreeMutationFailure([
          toInvalidWorktreeBranchNameIssue(invalidBranchIssue.detail),
        ]);
      }

      // Git accepts an already-existing empty directory as a worktree target; the composer
      // flow needs a deterministic failure instead, so reject any existing path up front.
      if (await fileExists(normalizedTargetPath)) {
        return toWorktreeMutationFailure([
          {
            code: "target-path-exists",
            message: "Target path already exists.",
          },
        ]);
      }

      const normalizedBaseBranch = baseBranch?.trim();
      // An existing branch is checked out as-is (baseBranch only applies to a new branch);
      // this path also lets Git report "is already used by worktree at" for occupied branches.
      const branchAlreadyExists = await localBranchExists(resolution, normalizedBranchName);
      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        // `--` ends option parsing before the positionals: the target path and the
        // external baseBranch/branchName cannot be consumed as worktree options.
        args: branchAlreadyExists
          ? ["worktree", "add", "--", normalizedTargetPath, normalizedBranchName]
          : normalizedBaseBranch
            ? [
                "worktree",
                "add",
                "-b",
                normalizedBranchName,
                "--",
                normalizedTargetPath,
                normalizedBaseBranch,
              ]
            : ["worktree", "add", "-b", normalizedBranchName, "--", normalizedTargetPath],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      if (result.timedOut || result.outputTruncated) {
        ensureGitCommandSucceeded("git worktree add", result);
      }

      if (result.exitCode !== 0) {
        const issues = parseGitWorktreeIssues(result);
        // Only roll back a branch this call created. `branch-already-exists` means a concurrent
        // creator owns the ref, so it must not be deleted here.
        if (
          !branchAlreadyExists &&
          !issues.some((issue) => issue.code === "branch-already-exists")
        ) {
          await rollbackCreatedWorktreeBranch(
            resolution,
            normalizedBranchName,
            normalizedBaseBranch || "HEAD",
          );
        }
        return toWorktreeMutationFailure(issues);
      }

      return {
        ok: true,
        worktreePath: normalizedTargetPath,
        branchName: normalizedBranchName,
        issues: [],
      };
    },

    async removeWorktree(
      workspacePath: string,
      targetPath: string,
      force?: boolean,
    ): Promise<GitWorktreeRemoveResult> {
      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable) {
        return { ok: false, issues: [toGitUnavailableWorktreeIssue()] };
      }
      if (!resolution.isRepository) {
        return { ok: false, issues: [toNotARepositoryWorktreeIssue()] };
      }

      const normalizedTargetPath = targetPath.trim();
      if (normalizedTargetPath.length === 0 || !isAbsolute(normalizedTargetPath)) {
        return {
          ok: false,
          issues: [
            {
              code: "target-path-invalid",
              message: "Target path must be a non-empty absolute path.",
            },
          ],
        };
      }

      // The service guards Git semantics only (linked non-main worktree); whether the entry is
      // the current workspace or has open tabs is a UI-layer concern and stays there.
      // Porcelain lists realpath'd entries (e.g. /var -> /private/var on macOS), so compare
      // against the resolved target; fall back to the raw path when it does not exist yet.
      const worktrees = await this.listWorktrees(workspacePath);
      let comparableTargetPath = toComparableWorktreePath(resolve(normalizedTargetPath));
      try {
        comparableTargetPath = toComparableWorktreePath(await realpath(normalizedTargetPath));
      } catch {
        // Path already gone or unreadable: the resolved guess above is the best comparator.
      }
      const target = worktrees.worktrees.find(
        (entry) => toComparableWorktreePath(entry.path) === comparableTargetPath,
      );
      if (!target || target.isMain) {
        return {
          ok: false,
          issues: [
            {
              code: "worktree-not-found",
              message: "The path is not a removable linked worktree of this repository.",
            },
          ],
        };
      }

      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        // `--` ends option parsing before the external target path.
        args: force
          ? ["worktree", "remove", "-f", "-f", "--", normalizedTargetPath]
          : ["worktree", "remove", "--", normalizedTargetPath],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      if (result.timedOut || result.outputTruncated) {
        ensureGitCommandSucceeded("git worktree remove", result);
      }

      if (result.exitCode !== 0) {
        return { ok: false, issues: parseWorktreeRemoveIssues(result) };
      }

      return { ok: true, issues: [] };
    },

    async pruneWorktrees(workspacePath: string): Promise<GitWorktreePruneResult> {
      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable) {
        return {
          ok: false,
          prunedCount: 0,
          issues: [toGitUnavailableWorktreeIssue()],
        };
      }
      if (!resolution.isRepository) {
        return {
          ok: false,
          prunedCount: 0,
          issues: [toNotARepositoryWorktreeIssue()],
        };
      }

      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        // --expire now makes the outcome deterministic (nothing stays back "not yet expired");
        // --verbose prints one line per removed stale record, used only for the count.
        args: ["worktree", "prune", "--verbose", "--expire", "now"],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      if (result.timedOut || result.outputTruncated) {
        ensureGitCommandSucceeded("git worktree prune", result);
      }

      if (result.exitCode !== 0) {
        return {
          ok: false,
          prunedCount: 0,
          issues: parseGitWorktreeIssues(result),
        };
      }

      // git worktree prune --verbose reports removed records on stderr (verified against the
      // git CLI); older builds may print to stdout, so fall back when stderr has no lines.
      const prunedCount =
        countNonEmptyLines(result.stderr) > 0
          ? countNonEmptyLines(result.stderr)
          : countNonEmptyLines(result.stdout);
      return { ok: true, prunedCount, issues: [] };
    },

    async getCommitGraph(
      workspacePath: string,
      maxCount?: number,
      skip?: number,
    ): Promise<GitCommitGraphSnapshot> {
      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable || !resolution.isRepository) {
        return {
          resolution,
          commits: [],
          hasMore: false,
        };
      }

      const normalizedMaxCount = normalizeGitGraphMaxCount(maxCount);
      const normalizedSkip = normalizeGitGraphSkip(skip);
      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: [
          "log",
          // --all includes internal hidden refs such as refs/zcode/checkpoints in Git Graph.
          // Graph shows only user-visible history, so limit it to HEAD, branches, tags, and remote branches.
          "HEAD",
          "--branches",
          "--tags",
          "--remotes",
          "--date-order",
          "--topo-order",
          `--skip=${normalizedSkip}`,
          `--max-count=${normalizedMaxCount + 1}`,
          "--format=%H%x00%P%x00%an%x00%at%x00%s%x00%D%x1e",
        ],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });

      if (result.exitCode !== 0) {
        const stderr = result.stderr.toLowerCase();
        if (
          stderr.includes("does not have any commits yet") ||
          stderr.includes("your current branch") ||
          stderr.includes("bad default revision") ||
          stderr.includes("ambiguous argument 'head'")
        ) {
          return {
            resolution,
            commits: [],
            hasMore: false,
          };
        }

        ensureGitCommandSucceeded("git log visible refs", result);
      }

      const parsedCommits = parseGitGraphRecords(result.stdout);
      return {
        resolution,
        commits: parsedCommits.slice(0, normalizedMaxCount),
        hasMore: parsedCommits.length > normalizedMaxCount,
      };
    },

    async switchBranch(
      workspacePath: string,
      targetBranchName: string,
    ): Promise<GitBranchMutationResult> {
      const status = await this.getStatus(workspacePath);
      const resolution = ensureRepositoryAvailable(status.resolution, "switch branches");
      const normalizedBranchName = targetBranchName.trim();
      if (normalizedBranchName.length === 0) {
        return toBranchMutationFailure({
          action: "switch",
          branchName: null,
          summary: status.summary,
          issues: [toInvalidBranchNameIssue()],
        });
      }

      if (
        status.summary.headRefType === "branch" &&
        status.summary.branchName === normalizedBranchName
      ) {
        return toBranchMutationSuccess({
          action: "switch",
          branchName: normalizedBranchName,
          didChange: false,
          created: false,
          summary: status.summary,
        });
      }

      // Prefer the known blocking state for the current repository so the UI does not show only a vague native Git error.
      if (status.entries.some((entry) => entry.isConflicted)) {
        return toBranchMutationFailure({
          action: "switch",
          branchName: normalizedBranchName,
          summary: status.summary,
          issues: [
            {
              code: "conflicts-present",
              message: "Repository still has unresolved conflicts.",
            },
          ],
        });
      }

      if (await hasOperationInProgress(resolution)) {
        return toBranchMutationFailure({
          action: "switch",
          branchName: normalizedBranchName,
          summary: status.summary,
          issues: [
            {
              code: "operation-in-progress",
              message: "Another Git operation is still in progress.",
            },
          ],
        });
      }

      const invalidBranchIssue = await validateBranchName(resolution, normalizedBranchName);
      if (invalidBranchIssue) {
        return toBranchMutationFailure({
          action: "switch",
          branchName: normalizedBranchName,
          summary: status.summary,
          issues: [invalidBranchIssue],
        });
      }

      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: ["switch", "--no-guess", normalizedBranchName],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      if (result.exitCode !== 0) {
        return toBranchMutationFailure({
          action: "switch",
          branchName: normalizedBranchName,
          summary: status.summary,
          issues: parseGitBranchMutationIssues(result),
        });
      }

      invalidate(workspacePath);
      const nextStatus = await this.getStatus(workspacePath);
      return toBranchMutationSuccess({
        action: "switch",
        branchName: normalizedBranchName,
        didChange: true,
        created: false,
        summary: nextStatus.summary,
      });
    },

    async createBranchAndSwitch(
      workspacePath: string,
      branchName: string,
      startPoint?: string,
    ): Promise<GitBranchMutationResult> {
      const status = await this.getStatus(workspacePath);
      const resolution = ensureRepositoryAvailable(status.resolution, "create and switch branches");
      const normalizedBranchName = branchName.trim();
      if (normalizedBranchName.length === 0) {
        return toBranchMutationFailure({
          action: "create-and-switch",
          branchName: null,
          summary: status.summary,
          issues: [toInvalidBranchNameIssue()],
        });
      }

      if (status.entries.some((entry) => entry.isConflicted)) {
        return toBranchMutationFailure({
          action: "create-and-switch",
          branchName: normalizedBranchName,
          summary: status.summary,
          issues: [
            {
              code: "conflicts-present",
              message: "Repository still has unresolved conflicts.",
            },
          ],
        });
      }

      if (await hasOperationInProgress(resolution)) {
        return toBranchMutationFailure({
          action: "create-and-switch",
          branchName: normalizedBranchName,
          summary: status.summary,
          issues: [
            {
              code: "operation-in-progress",
              message: "Another Git operation is still in progress.",
            },
          ],
        });
      }

      const invalidBranchIssue = await validateBranchName(resolution, normalizedBranchName);
      if (invalidBranchIssue) {
        return toBranchMutationFailure({
          action: "create-and-switch",
          branchName: normalizedBranchName,
          summary: status.summary,
          issues: [invalidBranchIssue],
        });
      }

      const normalizedStartPoint = startPoint?.trim();
      // startPoint may come from external input; if its value begins with `-`,
      // Git continues parsing it as a switch option instead of a starting ref.
      // Insert `--` explicitly to end option parsing and ensure subsequent values are treated as positional arguments.
      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: normalizedStartPoint
          ? ["switch", "--no-guess", "-c", normalizedBranchName, "--", normalizedStartPoint]
          : ["switch", "--no-guess", "-c", normalizedBranchName],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      if (result.exitCode !== 0) {
        return toBranchMutationFailure({
          action: "create-and-switch",
          branchName: normalizedBranchName,
          summary: status.summary,
          issues: parseGitBranchMutationIssues(result),
        });
      }

      invalidate(workspacePath);
      const nextStatus = await this.getStatus(workspacePath);
      return toBranchMutationSuccess({
        action: "create-and-switch",
        branchName: normalizedBranchName,
        didChange: true,
        created: true,
        summary: nextStatus.summary,
      });
    },

    // getDiff 的 diff 参数（external diff 与 textconv 禁用）由 GitCommandProvider 统一追加。
    async getDiff(params: GitDiffQuery): Promise<GitDiffResult> {
      const resolution = await this.resolveRepository(params.workspacePath);
      const absolutePath = isAbsolute(params.path)
        ? params.path
        : resolve(params.workspacePath, params.path.split("/").join(sep));
      if (!resolution.isGitAvailable) {
        return toUnavailableDiff(
          absolutePath,
          "Git binary is not available in the current environment.",
        );
      }

      if (!resolution.isRepository) {
        return toUnavailableDiff(absolutePath, "Workspace is not inside a Git repository.");
      }

      const repoRelativePath = await normalizeInputPath(resolution, params.path);
      if (params.sourceId === "branch") {
        const status = await this.getStatus(params.workspacePath);
        const base = await resolveBranchComparisonBase(
          commandProvider,
          resolution.repoRoot,
          status.summary.trackingBranchName,
        );
        const branchDiffResult = await commandProvider.run({
          cwd: resolution.repoRoot,
          args: ["diff", "--no-color", "--binary", "--find-renames", base, "--", repoRelativePath],
          timeoutMs: DEFAULT_GIT_DIFF_TIMEOUT_MS,
          maxOutputBytes: DEFAULT_GIT_DIFF_BYTES,
        });
        const parsedBranchDiff = toDiffResult(absolutePath, branchDiffResult, {
          emptySummary: "No branch comparison diff is available for this file.",
        });
        const baseContent = await readGitBlobPreviewContent({
          commandProvider,
          repoRoot: resolution.repoRoot,
          ref: base,
          repoRelativePath,
        });
        const workingContent = await readWorkingTreePreviewContent(absolutePath);
        if (status.entries.some((entry) => entry.path === repoRelativePath && entry.isUntracked)) {
          if (baseContent === null) {
            return branchDiffResult.stdout
              ? toUnavailableDiff(absolutePath, "Branch base content is not previewable.")
              : await this.getDiff({
                  ...params,
                  sourceId: "unstaged",
                  staged: false,
                });
          }
          const restored = await compareRestoredBranchFile(
            commandProvider,
            resolution.repoRoot,
            absolutePath,
            base,
            repoRelativePath,
            false,
          );
          return withDiffContents(
            toDiffResult(absolutePath, restored, { allowedExitCodes: [0, 1] }),
            toCompleteDiffContents(baseContent, workingContent),
          );
        }
        return withDiffContents(
          parsedBranchDiff,
          toCompleteDiffContents(baseContent, workingContent),
        );
      }

      const staged = params.staged ?? params.sourceId === "staged";
      const diffResult = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: staged
          ? ["diff", "--cached", "--no-color", "--binary", "--", repoRelativePath]
          : ["diff", "--no-color", "--binary", "--", repoRelativePath],
        timeoutMs: DEFAULT_GIT_DIFF_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_DIFF_BYTES,
      });
      const parsedDiff = toDiffResult(absolutePath, diffResult, {
        emptySummary: "No Git diff is available for this file.",
      });
      if (parsedDiff.availability !== "unavailable" || staged) {
        const contents = staged
          ? await readStagedDiffContents({
              commandProvider,
              repoRoot: resolution.repoRoot,
              repoRelativePath,
            })
          : await readUnstagedDiffContents({
              absolutePath,
              commandProvider,
              repoRoot: resolution.repoRoot,
              repoRelativePath,
            });
        return withDiffContents(parsedDiff, contents);
      }

      // Untracked files do not appear in `git diff`, so generate a stable single-file patch first.
      // If the file cannot be previewed as text, fall back to `--no-index` to support binary and other special cases.
      if (!(await fileExists(absolutePath))) {
        return parsedDiff;
      }

      const normalizedUntrackedDiff = await buildUntrackedTextDiffResult(
        absolutePath,
        repoRelativePath,
        DEFAULT_GIT_DIFF_BYTES,
      );
      if (normalizedUntrackedDiff) {
        return normalizedUntrackedDiff;
      }

      const noIndexDiffResult = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: [
          "diff",
          "--no-index",
          "--no-color",
          "--binary",
          getGitNullDevicePath(),
          absolutePath,
        ],
        timeoutMs: DEFAULT_GIT_DIFF_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_DIFF_BYTES,
      });
      return toDiffResult(absolutePath, noIndexDiffResult, {
        allowedExitCodes: [0, 1],
        emptySummary: "No previewable diff is available for this file.",
      });
    },

    async getBranchComparison(workspacePath: string): Promise<GitBranchComparisonSnapshot> {
      const status = await this.getStatus(workspacePath);
      if (!status.resolution.isGitAvailable || !status.resolution.isRepository) {
        return {
          resolution: status.resolution,
          baseRef: status.summary.trackingBranchName,
          headRef: status.summary.branchName ?? "HEAD",
          comparisonLabel: null,
          changes: [],
        };
      }

      const repoRoot = status.resolution.repoRoot;
      const base = await resolveBranchComparisonBase(
        commandProvider,
        repoRoot,
        status.summary.trackingBranchName,
      );
      const result = await commandProvider.run({
        cwd: repoRoot,
        args: ["diff", "--numstat", "-z", "--find-renames", base, "--"],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      ensureGitCommandSucceeded("git diff --numstat merge-base", result);

      const stats = parseNumstat(result.stdout);
      // Not in upstream 4.1.2 (it only matches map keys): rename detection can hide a base path that
      // was recreated untracked as the source of a rename, so match rename sources as well.
      const renameTargets = new Map<string, string>();
      for (const [path, stat] of stats) {
        if (stat.kind === "renamed" && stat.originalPath) {
          renameTargets.set(stat.originalPath, path);
        }
      }
      for (const [path, untrackedStat] of status.untrackedStats) {
        const renamedTo = renameTargets.get(path);
        if (!stats.has(path) && renamedTo === undefined) {
          stats.set(path, { ...untrackedStat, kind: "added" });
          continue;
        }
        if (renamedTo !== undefined) {
          // Split the rename: the target becomes a plain addition and the source is compared below.
          const added = await commandProvider.run({
            cwd: repoRoot,
            args: ["diff", "--numstat", "-z", "--no-renames", base, "--", renamedTo],
            timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
            maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
          });
          ensureGitCommandSucceeded("git diff --numstat --no-renames", added);
          const addedStat = parseNumstat(added.stdout).get(renamedTo);
          stats.delete(renamedTo);
          stats.set(renamedTo, {
            added: addedStat?.added ?? 0,
            removed: addedStat?.removed ?? 0,
            kind: "added",
          });
        }
        const baseContent = await readGitBlobPreviewContent({
          commandProvider,
          repoRoot,
          ref: base,
          repoRelativePath: path,
        });
        if (baseContent === null) {
          throw new Error("Cannot compare a restored file with unreadable branch base content.");
        }
        const compared = await compareRestoredBranchFile(
          commandProvider,
          repoRoot,
          resolve(repoRoot, ...path.split("/")),
          base,
          path,
          true,
        );
        ensureGitCommandSucceeded("git diff --no-index --numstat", compared, [0, 1]);
        stats.delete(path);
        const restoredStat = parseNumstat(compared.stdout).values().next().value;
        if (restoredStat) {
          stats.set(path, {
            added: restoredStat.added,
            removed: restoredStat.removed,
          });
        }
      }

      const changes = Array.from(stats.entries()).map(
        ([path, stat]): GitBranchComparisonChange => ({
          path,
          originalPath: stat.originalPath ?? null,
          kind: inferKindFromNumstat(stat),
          added: stat.added,
          removed: stat.removed,
        }),
      );
      const trackingBranchName = status.summary.trackingBranchName;

      return {
        resolution: status.resolution,
        baseRef: trackingBranchName,
        headRef: status.summary.branchName ?? "HEAD",
        comparisonLabel: trackingBranchName
          ? status.summary.branchName
            ? `${status.summary.branchName} -> ${trackingBranchName}`
            : `HEAD -> ${trackingBranchName}`
          : null,
        changes,
      };
    },

    async getBranchMergeStatus(workspacePath: string): Promise<GitBranchMergeStatus> {
      // Bugfix: контракт метода — «unknown без throw», но getStatus() внутри
      // ensureGitCommandSucceeded бросает на таймауте/ошибке git status.
      // Ошибка пробы наблюдения не должна рваться в UI — возвращаем полный unknown.
      let status: GitStatusSnapshot;
      try {
        status = await this.getStatus(workspacePath);
      } catch (error) {
        warnBranchMergeStatusOnce(workspacePath, "status-failed", {
          error: error instanceof Error ? error.message : String(error),
        });
        return {
          state: "unknown" satisfies GitBranchMergeState,
          baseRef: null,
          headRef: null,
          lastCommitAt: null,
        };
      }
      const toUnknown = (): GitBranchMergeStatus => ({
        state: "unknown" satisfies GitBranchMergeState,
        baseRef: null,
        headRef: status.summary.branchName,
        lastCommitAt: null,
      });
      if (
        !status.resolution.isGitAvailable ||
        !status.resolution.isRepository ||
        status.summary.headRefType !== "branch" ||
        !status.summary.branchName
      ) {
        return toUnknown();
      }

      // origin/HEAD is a local remote-tracking ref; its freshness depends on the
      // user's last fetch (this probe never touches the network).
      const baseRefResult = await commandProvider.run({
        cwd: status.resolution.repoRoot,
        args: ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      log.debug(undefined, "branch-merge-status origin/HEAD", {
        workspacePath,
        exitCode: baseRefResult.exitCode,
        stdout: baseRefResult.stdout,
      });
      if (baseRefResult.timedOut) {
        warnBranchMergeStatusOnce(workspacePath, "origin-HEAD-timeout", {
          durationMs: baseRefResult.durationMs,
        });
      }
      if (baseRefResult.timedOut || baseRefResult.exitCode !== 0) {
        return toUnknown();
      }
      const baseRef = baseRefResult.stdout.trim();
      if (!baseRef) {
        return toUnknown();
      }

      // %cI emits strict ISO-8601; empty output means the branch has no commits.
      const logResult = await commandProvider.run({
        cwd: status.resolution.repoRoot,
        args: ["log", "-1", "--format=%cI", "HEAD"],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      const lastCommitAt =
        logResult.exitCode === 0 && !logResult.timedOut ? logResult.stdout.trim() || null : null;

      // The default branch is trivially an ancestor of origin/HEAD, but it is
      // not a feature branch that has been merged into the default branch.
      const baseBranchName = baseRef.replace(/^origin\//, "");
      if (status.summary.branchName === baseBranchName) {
        return {
          state: "not_merged" satisfies GitBranchMergeState,
          baseRef,
          headRef: status.summary.branchName,
          lastCommitAt,
        };
      }

      // The exit code itself carries the state: 0 = ancestor, 1 = not an
      // ancestor, anything else (128: ref missing locally, timeout, …) = unknown
      // surfaced without throwing.
      const mergeBaseResult = await commandProvider.run({
        cwd: status.resolution.repoRoot,
        args: ["merge-base", "--is-ancestor", "HEAD", baseRef],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      log.debug(undefined, "branch-merge-status merge-base", {
        workspacePath,
        baseRef,
        exitCode: mergeBaseResult.exitCode,
        stderr: mergeBaseResult.stderr,
      });
      if (mergeBaseResult.timedOut) {
        warnBranchMergeStatusOnce(workspacePath, "merge-base-timeout", {
          durationMs: mergeBaseResult.durationMs,
        });
      }
      let state: GitBranchMergeState;
      if (mergeBaseResult.exitCode === 0 && !mergeBaseResult.timedOut) {
        state = "merged";
      } else if (mergeBaseResult.exitCode === 1 && !mergeBaseResult.timedOut) {
        state = "not_merged";
      } else {
        state = "unknown";
      }

      return {
        state,
        baseRef,
        headRef: status.summary.branchName,
        lastCommitAt,
      };
    },

    async readHeadBranch(workspacePath: string): Promise<string | null> {
      // Один symbolic-ref без полного статуса: валидация попаданий кэша
      // merge-статуса не должна стоить как сама проба. detached HEAD и любые
      // неуспехи читаются как null — попадание при этом принимается.
      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable || !resolution.isRepository) {
        return null;
      }
      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: ["symbolic-ref", "--short", "HEAD"],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      if (result.exitCode !== 0 || result.timedOut) {
        return null;
      }
      return result.stdout.trim() || null;
    },

    async stage(workspacePath: string, paths: string[]): Promise<void> {
      const resolution = ensureRepositoryAvailable(
        await this.resolveRepository(workspacePath),
        "stage paths",
      );
      const repoPaths = Array.from(
        new Set(await Promise.all(paths.map((path) => normalizeInputPath(resolution, path)))),
      );
      if (repoPaths.length === 0) {
        return;
      }

      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: ["add", "--", ...repoPaths],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      });
      ensureGitCommandSucceeded("git add", result);
      invalidate(workspacePath);
    },

    async unstage(workspacePath: string, paths: string[]): Promise<void> {
      const resolution = ensureRepositoryAvailable(
        await this.resolveRepository(workspacePath),
        "unstage paths",
      );
      const repoPaths = Array.from(
        new Set(await Promise.all(paths.map((path) => normalizeInputPath(resolution, path)))),
      );
      if (repoPaths.length === 0) {
        return;
      }

      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: ["restore", "--staged", "--", ...repoPaths],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      });
      ensureGitCommandSucceeded("git restore --staged", result);
      invalidate(workspacePath);
    },

    async discard(workspacePath: string, paths: string[], staged: boolean): Promise<void> {
      const resolution = ensureRepositoryAvailable(
        await this.resolveRepository(workspacePath),
        "discard paths",
      );
      const repoPaths = Array.from(
        new Set(await Promise.all(paths.map((path) => normalizeInputPath(resolution, path)))),
      );
      if (repoPaths.length === 0) {
        return;
      }

      const result = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: staged
          ? ["restore", "--source=HEAD", "--staged", "--worktree", "--", ...repoPaths]
          : ["restore", "--worktree", "--", ...repoPaths],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      });
      ensureGitCommandSucceeded("git restore", result);
      invalidate(workspacePath);
    },

    async commit(
      workspacePath: string,
      message: string,
      paths?: string[],
      options?: { stagedOnly?: boolean },
    ): Promise<{ commitHash: string }> {
      const resolution = ensureRepositoryAvailable(
        await this.resolveRepository(workspacePath),
        "commit changes",
      );
      const trimmedMessage = message.trim();
      if (trimmedMessage.length === 0) {
        throw new Error("Commit message cannot be empty");
      }
      const repoPaths =
        paths && paths.length > 0
          ? Array.from(
              new Set(await Promise.all(paths.map((path) => normalizeInputPath(resolution, path)))),
            )
          : [];

      if (options?.stagedOnly && repoPaths.length > 0) {
        const scopedStatusResult = await commandProvider.run({
          cwd: resolution.repoRoot,
          args: ["status", "--porcelain=v2", "-z", "--", ...repoPaths],
          timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
          maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
        });
        ensureGitCommandSucceeded("git status selected paths", scopedStatusResult);

        const cleanupRepoPaths = Array.from(
          new Set([
            ...repoPaths,
            ...parseStatusPorcelain(scopedStatusResult.stdout)
              .entries.filter((entry) => repoPaths.includes(entry.path))
              .map((entry) => entry.originalPath)
              .filter((path): path is string => Boolean(path)),
          ]),
        );
        const stagedEntriesResult = await commandProvider.run({
          cwd: resolution.repoRoot,
          args: ["ls-files", "--stage", "-z", "--", ...repoPaths],
          timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
          maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
        });
        ensureGitCommandSucceeded("git ls-files selected staged entries", stagedEntriesResult);
        const stagedEntries = parseGitIndexEntries(stagedEntriesResult.stdout);
        if (stagedEntries.some((entry) => entry.stage !== "0")) {
          throw new Error("Cannot commit selected staged paths while index conflicts exist.");
        }

        const headResult = await commandProvider.run({
          cwd: resolution.repoRoot,
          args: ["rev-parse", "--verify", "HEAD"],
          timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        });
        const parentHash = headResult.exitCode === 0 ? headResult.stdout.trim() : null;
        const tempIndexDir = await mkdtemp(join(tmpdir(), "zcode-git-index-"));
        const tempIndexPath = join(tempIndexDir, "index");
        const tempIndexEnv = { GIT_INDEX_FILE: tempIndexPath };

        try {
          const readTreeResult = await commandProvider.run({
            cwd: resolution.repoRoot,
            args: parentHash ? ["read-tree", parentHash] : ["read-tree", "--empty"],
            env: tempIndexEnv,
            timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
          });
          ensureGitCommandSucceeded("git read-tree selected commit base", readTreeResult);

          if (cleanupRepoPaths.length > 0) {
            const removeResult = await commandProvider.run({
              cwd: resolution.repoRoot,
              args: ["update-index", "--force-remove", "--", ...cleanupRepoPaths],
              env: tempIndexEnv,
              timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
            });
            ensureGitCommandSucceeded("git update-index remove selected paths", removeResult);
          }

          for (const entry of stagedEntries) {
            const addResult = await commandProvider.run({
              cwd: resolution.repoRoot,
              args: [
                "update-index",
                "--add",
                "--cacheinfo",
                entry.mode,
                entry.objectHash,
                entry.path,
              ],
              env: tempIndexEnv,
              timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
            });
            ensureGitCommandSucceeded("git update-index add selected paths", addResult);
          }

          const scopedCommitResult = await commandProvider.run({
            cwd: resolution.repoRoot,
            args: ["commit", "-m", trimmedMessage],
            env: tempIndexEnv,
            timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
            maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
          });
          ensureGitCommandSucceeded("git commit selected staged paths", scopedCommitResult);

          const hashResult = await commandProvider.run({
            cwd: resolution.repoRoot,
            args: ["rev-parse", "HEAD"],
            timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
          });
          ensureGitCommandSucceeded("git rev-parse selected commit HEAD", hashResult);
          const commitHash = hashResult.stdout.trim();

          // Do not replace the real index with the temporary index when committing current-session files.
          // Sync only committed paths to the new HEAD and leave other staged files for the user to commit manually.
          const resetSelectedResult = await commandProvider.run({
            cwd: resolution.repoRoot,
            args: ["reset", "--quiet", "HEAD", "--", ...cleanupRepoPaths],
            timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
          });
          ensureGitCommandSucceeded("git reset selected committed paths", resetSelectedResult);
          invalidate(workspacePath);
          return { commitHash };
        } finally {
          await rm(tempIndexDir, { recursive: true, force: true });
        }
      }

      const commitResult = await commandProvider.run({
        cwd: resolution.repoRoot,
        args:
          repoPaths.length > 0
            ? ["commit", "-m", trimmedMessage, "--", ...repoPaths]
            : ["commit", "-m", trimmedMessage],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        maxOutputBytes: DEFAULT_GIT_OUTPUT_BYTES,
      });
      ensureGitCommandSucceeded("git commit", commitResult);
      invalidate(workspacePath);

      const hashResult = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: ["rev-parse", "HEAD"],
        timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
      });
      ensureGitCommandSucceeded("git rev-parse HEAD", hashResult);
      return { commitHash: hashResult.stdout.trim() };
    },

    async push(workspacePath: string): Promise<GitPushResult> {
      const status = await this.getStatus(workspacePath);
      const resolution = ensureRepositoryAvailable(status.resolution, "push changes");
      const branchName = status.summary.branchName?.trim() ?? "";
      if (status.summary.headRefType !== "branch" || branchName.length === 0) {
        throw new Error("Cannot push while HEAD is detached.");
      }

      const hasTrackingBranch = Boolean(status.summary.trackingBranchName);
      const remoteName = hasTrackingBranch
        ? parseTrackingRemoteName(status.summary.trackingBranchName)
        : await resolvePushRemote(status);
      const pushResult = await commandProvider.run({
        cwd: resolution.repoRoot,
        args: hasTrackingBranch
          ? ["push"]
          : ["push", "--set-upstream", remoteName ?? "origin", branchName],
        // Important logic: push is an explicit user action and may take longer because of pre-push hooks.
        // Use a longer timeout so the frontend does not report push failure before tests/check scripts finish.
        timeoutMs: DEFAULT_GIT_PUSH_TIMEOUT_MS,
        // Important logic: pre-push hooks may output full test logs.
        // Raise the output limit here so excessive hook output does not truncate the result before push actually completes.
        maxOutputBytes: DEFAULT_GIT_PUSH_OUTPUT_BYTES,
      });
      ensureGitCommandSucceeded("git push", pushResult);
      invalidate(workspacePath);

      const nextStatus = await this.getStatus(workspacePath);
      return {
        branchName,
        trackingBranchName: nextStatus.summary.trackingBranchName,
        remoteName: remoteName ?? parseTrackingRemoteName(nextStatus.summary.trackingBranchName),
        setUpstream: !hasTrackingBranch,
        summary: nextStatus.summary,
      };
    },

    async getIdentity(workspacePath: string): Promise<GitIdentity> {
      const resolution = await this.resolveRepository(workspacePath);
      if (!resolution.isGitAvailable || !resolution.isRepository) {
        return {
          userName: null,
          userEmail: null,
          nameSource: null,
          emailSource: null,
          scopeLabel: null,
        };
      }

      const [nameResult, emailResult] = await Promise.all([
        commandProvider.run({
          cwd: resolution.repoRoot,
          args: ["config", "--show-scope", "--show-origin", "--get", "user.name"],
          timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        }),
        commandProvider.run({
          cwd: resolution.repoRoot,
          args: ["config", "--show-scope", "--show-origin", "--get", "user.email"],
          timeoutMs: DEFAULT_GIT_COMMAND_TIMEOUT_MS,
        }),
      ]);

      const name = parseGitConfigValue(nameResult);
      const email = parseGitConfigValue(emailResult);
      return {
        userName: name.value,
        userEmail: email.value,
        nameSource: name.source,
        emailSource: email.source,
        scopeLabel: name.scope ?? email.scope ?? null,
      };
    },
  };
}
