/**
 * The permission matrix of the project memory write boundary goldens (see project-memory-write-goldens.ts): Node's real
 * `applyMemoryFilePermission` and `targetsMemoryFile` over tools, inputs, roots and base decisions.
 */
import {
  applyMemoryFilePermission,
  targetsMemoryFile,
} from "../../apps/zcode-cli/packages/core/src/tool/executor/memory-file-permission.ts";

export const ROOT = "/storage/memories/projects/project-0123456789abcdef/memory";
const CWD = "/workspace";

/** Characters that are invisible or easy to confuse in a source file are built from their code points. */
export const ch = (code: number): string => String.fromCharCode(code);

interface BaseDecision {
  name: string;
  decision: "allow" | "ask" | "deny";
  ruleId: string;
  alwaysAsk?: true;
}

const bases: BaseDecision[] = [
  { name: "build ask", decision: "ask", ruleId: "mode.build.sideEffect" },
  { name: "project ask rule", decision: "ask", ruleId: "rule.project.ask" },
  { name: "hook ask", decision: "ask", ruleId: "hook.PreToolUse.ask" },
  { name: "always ask", decision: "ask", ruleId: "tool.alwaysAsk", alwaysAsk: true },
  { name: "yolo allow", decision: "allow", ruleId: "mode.yolo" },
  { name: "project deny rule", decision: "deny", ruleId: "rule.project.deny" },
  { name: "plan deny", decision: "deny", ruleId: "mode.plan.nonReadOnly" },
  { name: "auto deny", decision: "deny", ruleId: "mode.auto.unimplemented" },
];

export const baseNames = bases.map((base) => base.name);

function baseResult(base: BaseDecision) {
  return {
    allowed: base.decision === "allow",
    decision: base.decision,
    escalated: base.decision === "ask",
    mode: "build",
    riskLevel: "medium",
    ruleId: base.ruleId,
    sideEffectScope: "workspace",
    ...(base.alwaysAsk ? { alwaysAsk: true } : {}),
  } as never;
}

interface Target {
  name: string;
  tool?: string;
  input: unknown;
  root?: string | null;
  cwd?: string;
}

const kelvin = ch(0x212a);
const zeroWidth = ch(0x200c);
const bidi = ch(0x202e);
const bom = ch(0xfeff);
const dottedI = ch(0x130);
const f = (path: string) => ({ file_path: path });
const sensitive = (name: string, segment: string): Target => ({
  name,
  input: f(`${ROOT}/${segment}/fact.md`),
});

const targets: Target[] = [
  { name: "plain file", input: f(`${ROOT}/user-preference.md`) },
  { name: "edit tool", tool: "Edit", input: f(`${ROOT}/user-preference.md`) },
  { name: "read tool", tool: "Read", input: f(`${ROOT}/user-preference.md`) },
  { name: "notebook tool", tool: "NotebookEdit", input: f(`${ROOT}/user-preference.md`) },
  { name: "bash tool", tool: "Bash", input: f(`${ROOT}/user-preference.md`) },
  { name: "nested file", input: f(`${ROOT}/nested/project-context.md`) },
  { name: "deep nested file", input: f(`${ROOT}/a/b/c/d.md`) },
  { name: "index file", input: f(`${ROOT}/MEMORY.md`) },
  { name: "upper case extension", input: f(`${ROOT}/user-preference.MD`) },
  { name: "mixed case extension", input: f(`${ROOT}/user-preference.Md`) },
  { name: "not markdown", input: f(`${ROOT}/user-preference.txt`) },
  { name: "no extension", input: f(`${ROOT}/user-preference`) },
  { name: "dot md only", input: f(`${ROOT}/.md`) },
  { name: "md in the middle", input: f(`${ROOT}/a.md.txt`) },
  { name: "sibling directory with the root as prefix", input: f(`${ROOT}-other/x.md`) },
  { name: "parent directory", input: f(`${ROOT}/../x.md`) },
  { name: "climbs out and back in", input: f(`${ROOT}/../memory/x.md`) },
  { name: "dot segments inside", input: f(`${ROOT}/./a/../b.md`) },
  { name: "double slashes", input: f(`${ROOT}//a///b.md`) },
  { name: "the root itself", input: f(ROOT) },
  { name: "the root with a trailing slash", input: f(`${ROOT}/`) },
  { name: "relative to the cwd", input: f("x.md") },
  { name: "relative into the root", input: f("notes/x.md"), cwd: ROOT },
  { name: "relative climbing to the root", input: f("../memory/x.md"), cwd: `${ROOT}/sub` },
  { name: "empty path", input: f("") },
  { name: "missing path", input: {} },
  { name: "numeric path", input: f(7 as never) },
  { name: "null input", input: null },
  { name: "string input", input: "x" },
  { name: "no root", input: f(`${ROOT}/x.md`), root: null },
  { name: "empty root", input: f(`${ROOT}/x.md`), root: "" },
  {
    name: "other root",
    input: f("/storage/agent-memory/reviewer/pref.md"),
    root: "/storage/agent-memory/reviewer",
  },
  { name: "root with trailing slash", input: f(`${ROOT}/x.md`), root: `${ROOT}/` },
  {
    name: "root under dot zcode",
    input: f("/home/u/.zcode/cli/memories/projects/p-0123456789abcdef/memory/x.md"),
    root: "/home/u/.zcode/cli/memories/projects/p-0123456789abcdef/memory",
  },
  {
    name: "project agent root",
    input: f("/workspace/.zcode/agent-memory/reviewer/x.md"),
    root: "/workspace/.zcode/agent-memory/reviewer",
  },
  { name: "file named like a sensitive segment", input: f(`${ROOT}/config.md`) },
  { name: "file named hooks", input: f(`${ROOT}/hooks`) },
  sensitive("dream journal directory", ".fork_dream-journal"),
  sensitive("dream journal directory upper case", ".FORK_DREAM-JOURNAL"),
  { name: "dream journal as a file", input: f(`${ROOT}/.fork_dream-journal.md`) },
  { name: "dream journal nested", input: f(`${ROOT}/a/.fork_dream-journal/run.md`) },
  sensitive("dream journal with a dot", ".fork_dream-journal."),
  sensitive("dream journal with a stream", ".fork_dream-journal:x"),
  sensitive("dream journal prefix only", ".fork_dream-journal-old"),
  { name: "backslash separator", input: f(`${ROOT}/a\\.git\\x.md`) },
  { name: "backslash in a safe name", input: f(`${ROOT}/a\\b.md`) },
  { name: "name starting with dot dot and a backslash", input: f(`${ROOT}/..\\x.md`) },
  { name: "name starting with two dots", input: f(`${ROOT}/..x.md`) },
  sensitive("git notes", ".git-notes"),
  { name: "git file", input: f(`${ROOT}/.git`) },
  sensitive("zero width in a segment", `.g${zeroWidth}it`),
  sensitive("bidi mark in a segment", `.git${bidi}`),
  sensitive("bom in a segment", `.git${bom}`),
  sensitive("kelvin sign in hooks", `hoo${kelvin}s`),
  { name: "kelvin sign in node_modules", input: f(`${ROOT}/node_modules/${kelvin}.md`) },
  sensitive("dotted capital I is not a segment", `${dottedI}ndex`),
  sensitive("trailing dot segment", ".git."),
  sensitive("trailing space segment", ".git "),
  sensitive("trailing dots and spaces", ".git. . "),
  sensitive("stream suffix", ".git:stream"),
  sensitive("colon first", ":git"),
  sensitive("upper case git", ".GIT"),
  sensitive("head", "HEAD"),
  sensitive("config directory", "config"),
  sensitive("objects", "objects"),
  { name: "refs", input: f(`${ROOT}/refs/heads/fact.md`) },
  sensitive("dot claude", ".claude"),
  sensitive("dot zcode", ".zcode"),
  sensitive("dot zcode upper case", ".ZCODE"),
  sensitive("skills", "skills"),
  sensitive("skills upper case", "Skills"),
  sensitive("commands", "commands"),
  sensitive("agents", "agents"),
  sensitive("cargo", ".cargo"),
  sensitive("devcontainer", ".devcontainer"),
  sensitive("yarn", ".yarn"),
  sensitive("mvn", ".mvn"),
  sensitive("husky", ".husky"),
  sensitive("githooks", ".githooks"),
  sensitive("vscode", ".vscode"),
  sensitive("idea", ".idea"),
  sensitive("node modules", "node_modules"),
  { name: "sensitive name as the last segment", input: f(`${ROOT}/a/skills.md`) },
  { name: "sensitive name with a markdown directory", input: f(`${ROOT}/skills.md/x.md`) },
  { name: "cyrillic name", input: f(`${ROOT}/преференция.md`) },
  { name: "spaces in the name", input: f(`${ROOT}/my notes.md`) },
  { name: "leading space in the path", input: f(` ${ROOT}/x.md`) },
  { name: "trailing space in the path", input: f(`${ROOT}/x.md `) },
  { name: "tilde", input: f("~/x.md") },
  {
    name: "extra fields are ignored",
    input: { file_path: `${ROOT}/x.md`, content: "x", old_string: "a" },
  },
];

export interface PermissionCase {
  name: string;
  tool: string;
  input: unknown;
  root: string | null;
  cwd: string;
  workspaceRoot: string;
  targets: boolean;
  /** For each base decision: whether Node replaced it with the `memory.file.markdown` allow. */
  overridden: Record<string, boolean>;
}

export const permissionCases: PermissionCase[] = targets.map((target) => {
  const tool = target.tool ?? "Write";
  const root = target.root === undefined ? ROOT : target.root;
  const cwd = target.cwd ?? CWD;
  const common = {
    executionInput: target.input,
    memoryRoot: root ?? undefined,
    toolName: tool,
    workingDirectory: cwd,
    workspaceRoot: CWD,
  };
  const overridden: Record<string, boolean> = {};
  for (const base of bases) {
    const result = applyMemoryFilePermission({ ...common, decision: baseResult(base) });
    overridden[base.name] = result.ruleId === "memory.file.markdown";
  }
  return {
    name: target.name,
    tool,
    input: target.input,
    root,
    cwd,
    workspaceRoot: CWD,
    targets: targetsMemoryFile(common),
    overridden,
  };
});
