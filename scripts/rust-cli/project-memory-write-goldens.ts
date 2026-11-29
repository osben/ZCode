#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the project memory write boundary goldens (rust-cli crates `policy` and `tools`, slice 3 of
 * specs/fork-rust-project-memory.md).
 *
 * Runs Node's real code:
 * - `applyMemoryFilePermission` and `targetsMemoryFile` (core/src/tool/executor/memory-file-permission.ts) over a matrix of
 *   tools, inputs and base decisions (project-memory-write-permission.ts), written to
 *   packages/rust-cli/crates/policy/tests/golden/memory-file-permission.json;
 * - `stampMemoryOriginSessionId` (core/src/memory/origin-session.ts, the `yaml` package) over named files
 *   (project-memory-write-stamps.ts) and a seeded corpus (project-memory-write-corpus.ts), written to
 *   packages/rust-cli/crates/tools/tests/golden/memory-stamp.json.
 *
 * The contracts package needs a build step, so a generator-only stub replaces it through a tsconfig `paths` map (the stub
 * is in `stubs/contracts-errors.ts`; the code under test only uses it to throw for an empty or relative base path, which
 * no input here does). Run from the repository root:
 *
 *   TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.memory-write-goldens.json \
 *     pnpm exec tsx scripts/rust-cli/project-memory-write-goldens.ts
 *
 * The paths are POSIX. The corpus is seeded, so a rerun writes the same files. Characters that are invisible or easy to
 * confuse (zero width marks, the byte order mark, the Kelvin sign) are written as JSON escapes.
 */
import { createRequire } from "node:module";
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { baseNames, permissionCases } from "./project-memory-write-permission.ts";
import { named } from "./project-memory-write-stamps.ts";
import { corpus } from "./project-memory-write-corpus.ts";

const here = dirname(fileURLToPath(import.meta.url));
const crates = join(here, "../../packages/rust-cli/crates");
const coreRequire = createRequire(join(here, "../../apps/zcode-cli/packages/core/package.json"));
const yamlVersion: string = coreRequire("yaml/package.json").version;

/** JSON with every character that a reader cannot see, or that is a long dash, as a `\u` escape. */
function json(value: unknown): string {
  const text = JSON.stringify(value, null, 2);
  let out = "";
  for (const char of text) {
    const code = char.codePointAt(0)!;
    const hidden =
      (code >= 0x80 && code <= 0x9f) ||
      (code >= 0x2000 && code <= 0x206f) ||
      code === 0xfeff ||
      code === 0x212a ||
      code === 0x130;
    out += hidden ? `\\u${code.toString(16).padStart(4, "0")}` : char;
  }
  return `${out}\n`;
}

function write(path: string, value: unknown): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, json(value));
  console.log(`wrote ${path}`);
}

const stamped = [...named, ...corpus];
write(join(crates, "policy/tests/golden/memory-file-permission.json"), {
  generator: "scripts/rust-cli/project-memory-write-goldens.ts",
  bases: baseNames,
  cases: permissionCases,
});
write(join(crates, "tools/tests/golden/memory-stamp.json"), {
  generator: "scripts/rust-cli/project-memory-write-goldens.ts",
  yaml: yamlVersion,
  cases: stamped,
});
console.log(
  `${permissionCases.length} permission cases, ${stamped.length} stamp cases (${stamped.filter((c) => c.expected !== c.content).length} stamped by Node)`,
);
