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
    name: "JavaScript trim stops at U+0085, so the BOM behind it stays",
    files: { "proj/AGENTS.md": "\u0085 ﻿body﻿ \u0085\n" },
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
