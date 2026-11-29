// The manifest scan of the extraction goldens: Node's scanMemoryManifest over a real directory with fixed modification times.
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createNodeFileSystemAdapter } from "../../apps/zcode-cli/packages/adapters/src/fs/index.ts";
import {
  formatMemoryManifest,
  scanMemoryManifest,
} from "../../apps/zcode-cli/packages/core/src/memory/recall/manifest.ts";

// ---------------------------------------------------------------- manifest scan

interface FixtureFile {
  path: string;
  content?: string;
  mtimeMs: number;
  symlinkTo?: string;
}
const fm = (lines: string[]) => `---\n${lines.join("\n")}\n---\nbody\n`;
const manifestFixtures: { name: string; files: FixtureFile[]; scanRoot?: string }[] = [
  {
    name: "front matter variants",
    files: [
      {
        path: "database-test-policy.md",
        content: fm([
          "name: x",
          "description: Database tests must use the real database.",
          "metadata:",
          "  type: feedback",
        ]),
        mtimeMs: Date.UTC(2026, 6, 16, 1, 2, 3, 456),
      },
      {
        path: "nested/deep/top-level-type.md",
        content: fm(["description: top level type", "type: project"]),
        mtimeMs: Date.UTC(2026, 6, 15, 1, 2, 3),
      },
      {
        path: "no-front-matter.md",
        content: "just text\n",
        mtimeMs: Date.UTC(2026, 6, 14, 1, 2, 3),
      },
      {
        path: "quoted.md",
        content: fm(['description: "a: b # c"', "metadata:", "  type: reference"]),
        mtimeMs: Date.UTC(2026, 6, 13, 1, 2, 3),
      },
      {
        path: "folded.md",
        content: fm(["description: >-", "  one", "  two", "metadata:", "  type: user"]),
        mtimeMs: Date.UTC(2026, 6, 12, 1, 2, 3),
      },
      {
        path: "bad-yaml.md",
        content: fm(["description: a: b", "type: user"]),
        mtimeMs: Date.UTC(2026, 6, 11, 1, 2, 3),
      },
      {
        path: "unknown-type.md",
        content: fm(["description: d", "metadata:", "  type: other"]),
        mtimeMs: Date.UTC(2026, 6, 10, 1, 2, 3),
      },
      {
        path: "number-description.md",
        content: fm(["description: 12", "type: user"]),
        mtimeMs: Date.UTC(2026, 6, 9, 1, 2, 3),
      },
      {
        path: "empty-description.md",
        content: fm(['description: ""', "type: user"]),
        mtimeMs: Date.UTC(2026, 6, 8, 1, 2, 3),
      },
      {
        path: "bom-crlf.md",
        content: `﻿---\r\ndescription: with bom\r\ntype: feedback\r\n---\r\nbody\r\n`,
        mtimeMs: Date.UTC(2026, 6, 7, 1, 2, 3),
      },
      {
        path: "late-description.md",
        content: `---\n${Array.from({ length: 29 }, (_, i) => `k${i}: v`).join("\n")}\ndescription: too late\n---\n`,
        mtimeMs: Date.UTC(2026, 6, 6, 1, 2, 3),
      },
      {
        path: "unclosed.md",
        content: "---\ndescription: never closed\ntype: user\n",
        mtimeMs: Date.UTC(2026, 6, 5, 1, 2, 3),
      },
      {
        path: "dashes-not-first.md",
        content: "\n---\ndescription: second line\n---\n",
        mtimeMs: Date.UTC(2026, 6, 4, 1, 2, 3),
      },
      { path: "MEMORY.md", content: "- index\n", mtimeMs: Date.UTC(2026, 6, 20, 1, 2, 3) },
      {
        path: "nested/MEMORY.md",
        content: "- nested index\n",
        mtimeMs: Date.UTC(2026, 6, 20, 1, 2, 4),
      },
      { path: "notes.txt", content: "text\n", mtimeMs: Date.UTC(2026, 6, 20, 1, 2, 5) },
      { path: "UPPER.MD", content: "upper\n", mtimeMs: Date.UTC(2026, 6, 20, 1, 2, 6) },
      {
        path: ".fork_dream-journal/run/old.md",
        content: "journal\n",
        mtimeMs: Date.UTC(2026, 6, 20, 1, 2, 7),
      },
      {
        path: ".FORK_DREAM-JOURNAL/old.md",
        content: "journal\n",
        mtimeMs: Date.UTC(2026, 6, 20, 1, 2, 8),
      },
      {
        path: "../outside.md",
        content: fm(["description: outside", "type: user"]),
        mtimeMs: Date.UTC(2026, 6, 3, 1, 2, 3),
      },
      { path: "link.md", symlinkTo: "../outside.md", mtimeMs: 0 },
      { path: "broken.md", symlinkTo: "does-not-exist.md", mtimeMs: 0 },
    ],
  },
  { name: "empty directory", files: [] },
  { name: "missing directory", files: [], scanRoot: "does-not-exist" },
  {
    name: "more than 200 files keep the newest 200",
    files: Array.from({ length: 205 }, (_, i) => ({
      path: `f${String(i).padStart(3, "0")}.md`,
      content: fm([`description: file ${i}`, "type: user"]),
      mtimeMs: Date.UTC(2026, 0, 1) + i * 1000,
    })),
  },
];

const nodeFs = createNodeFileSystemAdapter();
export const manifestCases = [];
for (const fixture of manifestFixtures) {
  const dir = mkdtempSync(join(tmpdir(), "zcode-manifest-"));
  try {
    for (const file of fixture.files) {
      const target = join(dir, "root", file.path);
      mkdirSync(dirname(target), { recursive: true });
      if (file.symlinkTo) {
        symlinkSync(file.symlinkTo, target);
        continue;
      }
      writeFileSync(target, file.content ?? "");
      utimesSync(target, file.mtimeMs / 1000, file.mtimeMs / 1000);
    }
    mkdirSync(join(dir, "root"), { recursive: true });
    const scanDir = join(dir, "root", fixture.scanRoot ?? ".");
    const entries = await scanMemoryManifest({ fileSystem: nodeFs, rootDir: scanDir });
    manifestCases.push({
      name: fixture.name,
      scanRoot: fixture.scanRoot ?? null,
      files: fixture.files,
      expected: entries.map((entry) => ({
        filename: entry.filename,
        mtimeMs: entry.mtimeMs,
        description: entry.description ?? null,
        type: entry.type ?? null,
      })),
      formatted: formatMemoryManifest(entries),
    });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
