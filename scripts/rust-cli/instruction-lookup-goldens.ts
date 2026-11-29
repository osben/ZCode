#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the project instruction file lookup goldens (rust-cli crates/context, section "Project instruction file
 * lookup on the desktop app-server" of specs/fork-rust-agent-parity.md).
 *
 * Builds each scenario on a real temporary directory and runs Node's own `resolveContextSources`
 * (apps/zcode-cli/packages/adapters/src/context/index.ts: `findInstructionFile`, `findDefaultUserInstructionFile`,
 * `dedupeInstructionFileCandidates`, `findProjectRoot`). It writes
 * packages/rust-cli/crates/context/tests/golden/instruction-lookup.json. Rust replays every scenario
 * (crates/context/src/rules_lookup_tests.rs) with the Node lookup profile and must pick the same files.
 *
 * A second golden, instruction-sources.json, holds what Node announces from those files: the content of each source
 * (core `buildRequestUserContextSection`, which keeps the raw bytes of the first 100 KiB and `@include` lines as text),
 * the delta text (`renderInstructionDelta`) and the nested AGENTS.md discovery (`discoverNestedInstructions` over the
 * real Node file system adapter).
 *
 * All paths are relative to the scenario's temporary root. `git` lists the directories that hold a `.git` directory;
 * `home` is the directory used as HOME. Scenarios are the source of truth; edit them here and regenerate.
 *
 * The contracts package needs a build step, so a generator-only stub replaces it (a stub with the two names the adapter uses).
 * Run from the repository root:
 *   TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.instruction-lookup-goldens.json \
 *     pnpm exec tsx scripts/rust-cli/instruction-lookup-goldens.ts
 */
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { createNodeContextSourceAdapter } from "../../apps/zcode-cli/packages/adapters/src/context/index.ts";
import { createNodeFileSystemAdapter } from "../../apps/zcode-cli/packages/adapters/src/fs/index.ts";
import { buildRequestUserContextSection } from "../../apps/zcode-cli/packages/core/src/context/sections/request-user-context.ts";
import {
  createInstructionFile,
  INSTRUCTION_TYPE_PROJECT,
  INSTRUCTION_TYPE_USER,
  renderInstructionDelta,
} from "../../apps/zcode-cli/packages/core/src/context/sections/instruction-files.ts";
import { discoverNestedInstructions } from "../../apps/zcode-cli/packages/core/src/context/nested-instructions/discover.ts";
import { NestedInstructionTracker } from "../../apps/zcode-cli/packages/core/src/context/nested-instructions/tracker.ts";
import {
  sourceScenarios,
  nestedScenarios,
  type FileSpec,
} from "./instruction-sources-scenarios.ts";

interface Scenario {
  name: string;
  files: Record<string, string>;
  git: string[];
  cwd: string;
  home: string;
}

const scenarios: Scenario[] = [
  {
    name: "a stray parent file above the git root is ignored",
    files: { "AGENTS.md": "stray", "proj/AGENTS.md": "project" },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "a stray parent file above the git root is ignored when the project has no file",
    files: { "AGENTS.md": "stray" },
    git: ["proj"],
    cwd: "proj/src",
    home: "home",
  },
  {
    name: "the git root file beats the one above it",
    files: { "a/AGENTS.md": "above", "a/repo/AGENTS.md": "root" },
    git: ["a/repo"],
    cwd: "a/repo/src/deep",
    home: "home",
  },
  {
    name: "a nearer file beats the git root file",
    files: { "repo/AGENTS.md": "root", "repo/src/AGENTS.md": "near" },
    git: ["repo"],
    cwd: "repo/src/deep",
    home: "home",
  },
  {
    name: "a nearer file beats the git root file and the stray one",
    files: { "AGENTS.md": "stray", "repo/AGENTS.md": "root", "repo/src/AGENTS.md": "near" },
    git: ["repo"],
    cwd: "repo/src",
    home: "home",
  },
  {
    name: "a .zcode/AGENTS.md beside AGENTS.md is not read",
    files: { "p/AGENTS.md": "first", "p/.zcode/AGENTS.md": "second" },
    git: ["p"],
    cwd: "p",
    home: "home",
  },
  {
    name: "a .zcode/AGENTS.md alone is not a candidate",
    files: { "p/.zcode/AGENTS.md": "second", "AGENTS.md": "stray" },
    git: ["p"],
    cwd: "p/src",
    home: "home",
  },
  {
    name: "a nearer .zcode/AGENTS.md does not beat a farther AGENTS.md",
    files: { "repo/AGENTS.md": "root", "repo/src/.zcode/AGENTS.md": "near" },
    git: ["repo"],
    cwd: "repo/src",
    home: "home",
  },
  {
    name: "no git root takes the nearest file",
    files: { "AGENTS.md": "top", "a/AGENTS.md": "mid", "a/b/c/x": "" },
    git: [],
    cwd: "a/b/c",
    home: "home",
  },
  {
    name: "no git root walks to the filesystem root",
    files: { "AGENTS.md": "top", "a/b/c/x": "" },
    git: [],
    cwd: "a/b/c",
    home: "home",
  },
  {
    name: "the user file comes first and the project file second",
    files: { "home/.zcode/AGENTS.md": "user", "proj/AGENTS.md": "project" },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "the user file alone",
    files: { "home/.zcode/AGENTS.md": "user", "proj/x": "" },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "a project file that is the user file loads once and ends the search",
    files: { "home/.zcode/AGENTS.md": "user", "home/AGENTS.md": "above" },
    git: [],
    cwd: "home/.zcode",
    home: "home",
  },
  {
    name: "an empty first match still ends the search",
    files: { "AGENTS.md": "stray", "repo/src/AGENTS.md": "", "repo/AGENTS.md": "root" },
    git: ["repo"],
    cwd: "repo/src",
    home: "home",
  },
];

const here = dirname(fileURLToPath(import.meta.url));
const out = join(
  here,
  "../../packages/rust-cli/crates/context/tests/golden/instruction-lookup.json",
);

const cases = [];
for (const scenario of scenarios) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "instruction-lookup-")));
  try {
    for (const [path, content] of Object.entries(scenario.files)) {
      mkdirSync(dirname(join(root, path)), { recursive: true });
      writeFileSync(join(root, path), content);
    }
    mkdirSync(join(root, scenario.home), { recursive: true });
    mkdirSync(join(root, scenario.cwd), { recursive: true });
    for (const dir of scenario.git) mkdirSync(join(root, dir, ".git"), { recursive: true });
    const adapter = createNodeContextSourceAdapter({ env: { HOME: join(root, scenario.home) } });
    const snapshot = await adapter.resolveContextSources({
      workingDirectory: join(root, scenario.cwd),
      // Given, so that no git or shell facts are probed.
      envInfo: {
        cwd: join(root, scenario.cwd),
        platform: "linux",
        shell: "bash",
        osVersion: "",
        nodeVersion: "",
        isGitRepository: scenario.git.length > 0,
      },
      currentDate: "2026-11-29",
      userInstructions: {
        workingDirectory: join(root, scenario.cwd),
      },
    });
    cases.push({
      ...scenario,
      sources: (snapshot.userInstructions?.sources ?? []).map((source) => ({
        scope: source.scope,
        path: relative(root, source.filePath),
      })),
    });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

writeFileSync(out, `${JSON.stringify({ cases }, null, 2)}\n`);
console.log(`wrote ${cases.length} cases to ${out}`);

// ---- Sources, delta and nested discovery -------------------------------------------------------------------------

function fileBytes(spec: FileSpec): Buffer {
  if (typeof spec === "string") return Buffer.from(spec, "utf8");
  return Buffer.concat(spec.parts.map(([text, count]) => Buffer.from(text.repeat(count), "utf8")));
}

function build(root: string, files: Record<string, FileSpec>, git: string[], dirs: string[]): void {
  for (const [path, spec] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), fileBytes(spec));
  }
  for (const dir of dirs) mkdirSync(join(root, dir), { recursive: true });
  for (const dir of git) mkdirSync(join(root, dir, ".git"), { recursive: true });
}

const sourceCases = [];
for (const scenario of sourceScenarios) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "instruction-sources-")));
  try {
    build(root, scenario.files, scenario.git, [scenario.home, scenario.cwd]);
    const adapter = createNodeContextSourceAdapter({ env: { HOME: join(root, scenario.home) } });
    const cwd = join(root, scenario.cwd);
    const snapshot = await adapter.resolveContextSources({
      workingDirectory: cwd,
      envInfo: {
        cwd,
        platform: "linux",
        shell: "bash",
        osVersion: "",
        nodeVersion: "",
        isGitRepository: scenario.git.length > 0,
      },
      currentDate: "2026-11-29",
      userInstructions: { workingDirectory: cwd },
    });
    const section = buildRequestUserContextSection({ userInstructions: snapshot.userInstructions });
    // Paths in the text are relative to the scenario root, so that the golden does not depend on the temp directory.
    const announcement = section ? section.content.split(root).join("/t") : null;
    sourceCases.push({
      ...scenario,
      announcement: announcement !== null && announcement.length <= 4096 ? announcement : null,
      announcementBytes: announcement === null ? 0 : Buffer.byteLength(announcement),
      announcementSha256:
        announcement === null ? null : createHash("sha256").update(announcement).digest("hex"),
      announced: (section?.instructionFiles ?? []).map((file) => ({
        path: relative(root, file.path),
        type: file.type,
        bodyBytes: Buffer.byteLength(file.body),
        bodySha256: createHash("sha256").update(file.body).digest("hex"),
      })),
    });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

const nestedCases = [];
for (const scenario of nestedScenarios) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "instruction-nested-")));
  try {
    build(root, scenario.files, [], [scenario.workspace]);
    const workspaceRoot = join(root, scenario.workspace);
    const lines = await discoverNestedInstructions({
      priorityFiles: ["AGENTS.md"],
      rootSourcePaths: [],
      readHistory: () => ({ delivered: new Set<string>(), bytesDelivered: 0 }),
      tracker: new NestedInstructionTracker(),
      locations: [{ path: join(root, scenario.touched), kind: "file" }],
      touchedFiles: [join(root, scenario.touched)],
      workspaceRoot,
      maxReminderBytes: 1 << 20,
      measureReminderBytes: (reminder) => Buffer.byteLength(reminder.join("\n")),
      platform: "linux",
      fileSystem: createNodeFileSystemAdapter(),
      now: 0,
    });
    // Lines are: the marker lines, the intro, then per file `Instructions from: <relative>`, the content and, when cut,
    // the truncation notice. The Rust side compares the files with the content and the notice joined by a newline.
    const files: { path: string; lines: string[] }[] = [];
    for (const line of lines ?? []) {
      if (line.startsWith("Instructions from: ")) {
        files.push({ path: line.slice("Instructions from: ".length), lines: [] });
      } else {
        files[files.length - 1]?.lines.push(line);
      }
    }
    nestedCases.push({
      ...scenario,
      delivered: files.map(({ path, lines: body }) => ({ path, text: body.join("\n") })),
    });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

const deltaFiles = [
  createInstructionFile("/t/a/AGENTS.md", INSTRUCTION_TYPE_PROJECT, "  first body\n"),
  createInstructionFile("/home/u/.zcode/AGENTS.md", INSTRUCTION_TYPE_USER, "second body"),
];
const deltas = [
  {
    name: "two files changed and one removed after a compaction",
    changed: deltaFiles.map((file) => ({ path: file.path, type: file.type, body: file.body })),
    removed: ["/t/old/AGENTS.md"],
    reason: "compaction",
    text: renderInstructionDelta(deltaFiles, ["/t/old/AGENTS.md"], "compaction"),
  },
  {
    name: "only a removal at the start of a session",
    changed: [],
    removed: ["/t/old/AGENTS.md", "/t/older/AGENTS.md"],
    reason: "session_start",
    text: renderInstructionDelta([], ["/t/old/AGENTS.md", "/t/older/AGENTS.md"], "session_start"),
  },
];

const sourcesOut = join(
  here,
  "../../packages/rust-cli/crates/context/tests/golden/instruction-sources.json",
);
// Non-ASCII characters (the BOM, an em dash in Node's delta text) are written as escapes, so that the file is plain ASCII.
const sourcesJson = JSON.stringify(
  { sources: sourceCases, nested: nestedCases, deltas },
  null,
  2,
).replace(/[\u0080-￿]/g, (char) => `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`);
writeFileSync(sourcesOut, `${sourcesJson}\n`);
console.log(
  `wrote ${sourceCases.length} source, ${nestedCases.length} nested and ${deltas.length} delta cases to ${sourcesOut}`,
);
