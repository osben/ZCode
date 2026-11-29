#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the project memory root goldens (rust-cli crates/memory, slice 1 of specs/fork-rust-project-memory.md).
 *
 * Runs the real `resolveProjectMemoryRoot` (apps/zcode-cli/packages/core/src/memory/project-root.ts) for the inputs
 * below and writes packages/rust-cli/crates/memory/tests/golden/project-root.json. Rust replays every input
 * (crates/memory/src/project_root_tests.rs) and must produce the same root.
 *
 * A `win32` input only flips `process.platform` for that call: the source of the hash is lower-cased there. The path
 * itself is still resolved by the POSIX `node:path` that this script runs on, so the Windows inputs use POSIX shaped
 * paths. Scenarios are the source of truth; edit them here and regenerate.
 *
 * Run from the repository root:
 *   pnpm exec tsx scripts/rust-cli/project-memory-root-goldens.ts
 */
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { resolveProjectMemoryRoot } from "../../apps/zcode-cli/packages/core/src/memory/project-root.ts";

interface Scenario {
  name: string;
  workspacePath: string;
  workspaceIdentity?: string;
  platform?: "win32";
}

const CLI = "/data/cli";

const scenarios: Scenario[] = [
  { name: "plain path", workspacePath: "/Users/dev/repo" },
  { name: "spaces", workspacePath: "/Users/dev/My Project" },
  { name: "trailing slash", workspacePath: "/Users/dev/repo/" },
  { name: "parent segment", workspacePath: "/Users/dev/a/../repo" },
  { name: "dot and double slash", workspacePath: "/Users/dev//repo/./x" },
  { name: "cyrillic basename", workspacePath: "/Users/dev/проект" },
  { name: "accents", workspacePath: "/Users/dev/Café Ünï" },
  { name: "empty slug", workspacePath: "/Users/dev/日本語" },
  { name: "long basename", workspacePath: `/Users/dev/${"a".repeat(30)}-${"b".repeat(30)}` },
  { name: "dash after the cut", workspacePath: `/Users/dev/${"a".repeat(47)}-b` },
  { name: "hidden directory", workspacePath: "/Users/dev/.hidden" },
  { name: "dots and underscores", workspacePath: "/Users/dev/my.proj_v2-1" },
  { name: "filesystem root", workspacePath: "/" },
  { name: "climbs above the root", workspacePath: "/tmp/a/../../.." },
  { name: "edge dashes", workspacePath: "/x/--a--" },
  { name: "punctuation", workspacePath: "/x/***name***" },
  { name: "trailing space in name", workspacePath: "/Users/dev/My Project " },
  { name: "upper case", workspacePath: "/Users/dev/UPPER_Case" },
  { name: "dotted capital I", workspacePath: "/x/İstanbul" },
  { name: "kelvin sign", workspacePath: "/x/Kelvin" },
  { name: "emoji", workspacePath: "/Users/dev/proj-😀-x" },
  { name: "tilde", workspacePath: "/Users/dev/~x" },
  { name: "windows lower-cases the key", workspacePath: "/Users/Dev/Proj", platform: "win32" },
  {
    name: "remote identity",
    workspacePath: "/home/u/repo",
    workspaceIdentity: "remote:ssh-host:/home/u/repo",
  },
  { name: "identity is trimmed", workspacePath: "/Users/dev/repo", workspaceIdentity: "  id-1  " },
  {
    name: "blank identity falls back to the path",
    workspacePath: "/Users/dev/repo",
    workspaceIdentity: "   ",
  },
  {
    name: "empty identity falls back to the path",
    workspacePath: "/Users/dev/repo",
    workspaceIdentity: "",
  },
  { name: "unicode identity", workspacePath: "/Users/dev/repo", workspaceIdentity: "проект:1" },
  {
    name: "identity keeps its case on windows",
    workspacePath: "/Users/dev/repo",
    workspaceIdentity: "Remote:Host",
    platform: "win32",
  },
  {
    name: "js whitespace around the identity",
    workspacePath: "/Users/dev/repo",
    workspaceIdentity: " ﻿id ",
  },
  {
    name: "next line is not js whitespace",
    workspacePath: "/Users/dev/repo",
    workspaceIdentity: "\u0085id",
  },
];

const realPlatform = process.platform;
const cases = scenarios.map((scenario) => {
  if (scenario.platform) Object.defineProperty(process, "platform", { value: scenario.platform });
  try {
    const root = resolveProjectMemoryRoot({
      cliStorageRoot: CLI,
      workspacePath: scenario.workspacePath,
      ...(scenario.workspaceIdentity === undefined
        ? {}
        : { workspaceIdentity: scenario.workspaceIdentity }),
    });
    return { ...scenario, cliStorageRoot: CLI, root };
  } finally {
    Object.defineProperty(process, "platform", { value: realPlatform });
  }
});

const here = dirname(fileURLToPath(import.meta.url));
const out = join(here, "../../packages/rust-cli/crates/memory/tests/golden/project-root.json");
writeFileSync(out, `${JSON.stringify({ cases }, null, 2)}\n`);
console.log(`wrote ${cases.length} cases to ${out}`);
