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
 * All paths are relative to the scenario's temporary root. `git` lists the directories that hold a `.git` directory;
 * `home` is the directory used as HOME. Scenarios are the source of truth; edit them here and regenerate.
 *
 * The contracts package needs a build step, so a generator-only stub replaces it (a stub with the two names the adapter uses).
 * Run from the repository root:
 *   TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.instruction-lookup-goldens.json \
 *     pnpm exec tsx scripts/rust-cli/instruction-lookup-goldens.ts
 */
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { createNodeContextSourceAdapter } from "../../apps/zcode-cli/packages/adapters/src/context/index.ts";

interface Scenario {
  name: string;
  files: Record<string, string>;
  git: string[];
  cwd: string;
  home: string;
  priority?: string[];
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
    name: "the priority order inside one directory",
    files: { "p/AGENTS.md": "first", "p/.zcode/AGENTS.md": "second" },
    git: ["p"],
    cwd: "p",
    home: "home",
    priority: ["AGENTS.md", ".zcode/AGENTS.md"],
  },
  {
    name: "the second priority file is taken when the first is missing",
    files: { "p/.zcode/AGENTS.md": "second", "AGENTS.md": "stray" },
    git: ["p"],
    cwd: "p/src",
    home: "home",
    priority: ["AGENTS.md", ".zcode/AGENTS.md"],
  },
  {
    name: "a nearer second priority file beats a farther first priority file",
    files: { "p/AGENTS.md": "far first", "p/src/.zcode/AGENTS.md": "near second" },
    git: ["p"],
    cwd: "p/src",
    home: "home",
    priority: ["AGENTS.md", ".zcode/AGENTS.md"],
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
        ...(scenario.priority ? { priorityFiles: scenario.priority } : {}),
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
