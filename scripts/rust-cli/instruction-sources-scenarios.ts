/**
 * Scenarios of the instruction sources goldens (generator: instruction-lookup-goldens.ts). A file is a string or a list of
 * `[text, repeat]` parts, so that a file of a given size is not spelled out. Paths are relative to the scenario's
 * temporary root; `git` lists the directories that hold a `.git` directory.
 */
export type FileSpec = string | { parts: [string, number][] };

export interface SourceScenario {
  name: string;
  files: Record<string, FileSpec>;
  git: string[];
  cwd: string;
  home: string;
}

export interface NestedScenario {
  name: string;
  files: Record<string, FileSpec>;
  /** The workspace root, relative to the scenario's root. */
  workspace: string;
  /** The file a tool call touched, relative to the scenario's root. */
  touched: string;
}

const KIB = 1024;

export const sourceScenarios: SourceScenario[] = [
  {
    name: "only AGENTS.md loads, not the local file, the rules or the includes",
    files: {
      "home/.zcode/AGENTS.md": "user file\n@./other.md\n",
      "home/.zcode/rules/u.md": "user rule",
      "proj/AGENTS.md": "project file\n@./inc.md\n",
      "proj/AGENTS.local.md": "local file",
      "proj/inc.md": "included text",
      "proj/.zcode/rules/p.md": "plain project rule",
      "proj/.zcode/rules/c.md": '---\nglobs: ["src/**"]\n---\nconditional rule',
      "proj/.zcode/AGENTS.md": "dot zcode file",
    },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "the body is raw: frontmatter and comments stay",
    files: {
      "proj/AGENTS.md": '---\nglobs: ["a"]\n---\nbody <!-- a comment -->\n<!--\nblock\n-->\nend\n',
    },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "CRLF stays and a leading BOM is trimmed",
    files: { "proj/AGENTS.md": "﻿line one\r\nline two\r\n\r\n" },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "a file of exactly 100 KiB is not truncated",
    files: {
      "proj/AGENTS.md": {
        parts: [
          ["a", 100 * KIB - 1],
          ["\n", 1],
        ],
      },
    },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "a file of 100 KiB plus one byte is cut and marked",
    files: {
      "proj/AGENTS.md": {
        parts: [
          ["a", 100 * KIB - 1],
          ["\n", 1],
          ["z", 1],
        ],
      },
    },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "the cut falls inside a two byte character",
    files: {
      "proj/AGENTS.md": {
        parts: [
          ["a", 100 * KIB - 1],
          ["é", 1],
          ["tail", 1],
        ],
      },
    },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "the cut falls inside a three byte character",
    files: {
      "proj/AGENTS.md": {
        parts: [
          ["a", 100 * KIB - 2],
          ["€", 1],
          ["tail", 1],
        ],
      },
    },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "a file over 4 MiB still loads its first 100 KiB",
    files: { "proj/AGENTS.md": { parts: [["0123456\n", 700_000]] } },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "the user file is cut at 100 KiB too",
    files: {
      "home/.zcode/AGENTS.md": { parts: [["u", 100 * KIB + 5]] },
      "proj/AGENTS.md": "project",
    },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "a file with only whitespace announces nothing",
    files: { "proj/AGENTS.md": "  \n\t\n" },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
  {
    name: "no instruction file at all",
    files: { "proj/x": "" },
    git: ["proj"],
    cwd: "proj",
    home: "home",
  },
];

export const nestedScenarios: NestedScenario[] = [
  {
    name: "a nested AGENTS.md of a touched folder",
    files: { "ws/pkg/AGENTS.md": "pkg rules\n", "ws/pkg/src/a.ts": "" },
    workspace: "ws",
    touched: "ws/pkg/src/a.ts",
  },
  {
    name: "the workspace root file is not a nested file",
    files: { "ws/AGENTS.md": "root rules", "ws/pkg/src/a.ts": "" },
    workspace: "ws",
    touched: "ws/pkg/src/a.ts",
  },
  {
    name: "two levels come root first",
    files: {
      "ws/pkg/AGENTS.md": "outer",
      "ws/pkg/sub/AGENTS.md": "inner",
      "ws/pkg/sub/a.ts": "",
    },
    workspace: "ws",
    touched: "ws/pkg/sub/a.ts",
  },
  {
    name: "the local file, the rules and the dot zcode file are not read",
    files: {
      "ws/pkg/AGENTS.local.md": "local",
      "ws/pkg/.zcode/rules/r.md": "rule",
      "ws/pkg/.zcode/rules/c.md": '---\nglobs: ["src/**"]\n---\nconditional',
      "ws/pkg/.zcode/AGENTS.md": "dot zcode",
      "ws/pkg/src/a.ts": "",
    },
    workspace: "ws",
    touched: "ws/pkg/src/a.ts",
  },
  {
    name: "includes stay text and the body is not processed",
    files: {
      "ws/pkg/AGENTS.md": '---\nglobs: ["a"]\n---\n@./inc.md <!-- c -->\n',
      "ws/pkg/inc.md": "included",
      "ws/pkg/src/a.ts": "",
    },
    workspace: "ws",
    touched: "ws/pkg/src/a.ts",
  },
  {
    name: "CRLF becomes LF and trailing newlines go",
    files: { "ws/pkg/AGENTS.md": "one\r\ntwo\r\n\r\n\r\n", "ws/pkg/a.ts": "" },
    workspace: "ws",
    touched: "ws/pkg/a.ts",
  },
  {
    name: "a file of exactly 16 KiB is not cut",
    files: {
      "ws/pkg/AGENTS.md": { parts: [["a", 16 * KIB]] },
      "ws/pkg/a.ts": "",
    },
    workspace: "ws",
    touched: "ws/pkg/a.ts",
  },
  {
    name: "a file of 16 KiB plus one byte is cut with a notice",
    files: { "ws/pkg/AGENTS.md": { parts: [["a", 16 * KIB + 1]] }, "ws/pkg/a.ts": "" },
    workspace: "ws",
    touched: "ws/pkg/a.ts",
  },
  {
    name: "the 16 KiB cut falls inside a three byte character",
    files: {
      "ws/pkg/AGENTS.md": {
        parts: [
          ["a", 16 * KIB - 2],
          ["€", 1],
          ["tail", 1],
        ],
      },
      "ws/pkg/a.ts": "",
    },
    workspace: "ws",
    touched: "ws/pkg/a.ts",
  },
  {
    name: "a file over 4 MiB still loads its first 16 KiB",
    files: { "ws/pkg/AGENTS.md": { parts: [["0123456\n", 700_000]] }, "ws/pkg/a.ts": "" },
    workspace: "ws",
    touched: "ws/pkg/a.ts",
  },
  {
    name: "a touched file directly in the workspace root finds nothing",
    files: { "ws/AGENTS.md": "root", "ws/a.ts": "" },
    workspace: "ws",
    touched: "ws/a.ts",
  },
];
