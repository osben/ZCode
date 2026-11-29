#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the project memory extraction goldens (rust-cli, slice 4 of specs/fork-rust-project-memory.md).
 *
 * Runs Node's real code: the extraction prompt and manifest text, the manifest scan over a real directory, the
 * eligibility and message count, the scheduler (scripted with deferred executions), the memory agent tool policy, and
 * the memory agent loop with a fake model (the request shape). Writes the prompt texts under
 * packages/rust-cli/prompts/system/ (never typed by hand) and JSON under crates/memory/tests/golden/ and
 * crates/policy/tests/golden/. The sections live in the sibling project-memory-extraction-*.ts modules.
 *
 * Needs the workspace packages that core imports built once (they are git-ignored):
 *   (cd apps/zcode-cli/packages/contracts && pnpm exec tsc)
 *   (cd apps/zcode-cli/packages/dynamic-workflow && node scripts/generate-libs.mjs && pnpm exec tsc)
 * Run from the repository root:
 *   pnpm exec tsx scripts/rust-cli/project-memory-extraction-goldens.ts
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { DEFAULT_MEMORY_EXTRACTION_PROMPT } from "../../packages/shared/src/system-prompt.ts";
import { buildMemoryExtractionPrompt } from "../../apps/zcode-cli/packages/core/src/memory/extraction.ts";
import { MEMORY_ROOT } from "./project-memory-extraction-common.ts";
import { requestShapes } from "./project-memory-extraction-loop.ts";
import { manifestCases } from "./project-memory-extraction-manifest.ts";
import {
  eligibilityInputs,
  schedulerCases,
  sharedConversation,
} from "./project-memory-extraction-messages.ts";
import { catalog, policyResults, policyRoot } from "./project-memory-extraction-policy.ts";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "../..");
const memoryGolden = join(root, "packages/rust-cli/crates/memory/tests/golden");
const policyGolden = join(root, "packages/rust-cli/crates/policy/tests/golden");
const prompts = join(root, "packages/rust-cli/prompts/system");
mkdirSync(memoryGolden, { recursive: true });
mkdirSync(policyGolden, { recursive: true });

function write(path: string, value: unknown): void {
  writeFileSync(path, `${JSON.stringify(value, null, 2)}\n`);
}

// ---------------------------------------------------------------- prompt texts

// The existing-memories block is cut out of Node's own output around a one-line manifest, so its fixed text is never typed.
const SENTINEL_ENTRY = {
  filePath: `${MEMORY_ROOT}/x.md`,
  filename: "x.md",
  mtimeMs: Date.UTC(2026, 6, 16, 1, 2, 3),
};
const sentinelLine = "- x.md (2026-07-16T01:02:03.000Z)";
const withBlock = buildMemoryExtractionPrompt({
  manifest: [SENTINEL_ENTRY],
  messageCount: 0,
  override: "<{{existingMemories}}>",
});
const cut = withBlock.indexOf(sentinelLine);
if (cut < 0) throw new Error("manifest sentinel not found");
const existingHead = withBlock.slice(1, cut);
const existingTail = withBlock.slice(cut + sentinelLine.length, withBlock.length - 1);
writeFileSync(
  join(prompts, "project_memory_extraction.txt"),
  `${DEFAULT_MEMORY_EXTRACTION_PROMPT}\n`,
);
writeFileSync(
  join(prompts, "project_memory_extraction_existing.txt"),
  `${existingHead}{{manifest}}${existingTail}\n`,
);

interface ManifestEntryCase {
  filename: string;
  mtimeMs: number;
  description?: string;
  type?: string;
}
const toEntry = (entry: ManifestEntryCase) => ({
  ...entry,
  filePath: `${MEMORY_ROOT}/${entry.filename}`,
});

const manifestA: ManifestEntryCase[] = [
  {
    filename: "database-test-policy.md",
    mtimeMs: Date.UTC(2026, 6, 16, 1, 2, 3, 456),
    description: "Database tests must use the real database rather than mocks.",
    type: "feedback",
  },
  {
    filename: "nested/no-type.md",
    mtimeMs: Date.UTC(2025, 0, 2, 3, 4, 5),
    description: "no type here",
  },
  { filename: "bare.md", mtimeMs: 0 },
  { filename: "typed-only.md", mtimeMs: Date.UTC(2024, 11, 31, 23, 59, 59, 999), type: "user" },
];
const promptCases = [
  { name: "no manifest", manifest: [], messageCount: 1, override: null as string | null },
  { name: "manifest", manifest: manifestA, messageCount: 2, override: null },
  { name: "many messages", manifest: [manifestA[0]!], messageCount: 12345, override: null },
  {
    name: "override with both placeholders",
    manifest: [manifestA[0]!],
    messageCount: 3,
    override:
      "Review the last {{messageCount}} messages.{{existingMemories}}\nSave only durable facts.",
  },
  {
    name: "override without the block",
    manifest: manifestA,
    messageCount: 3,
    override: "Only {{messageCount}}.",
  },
  {
    name: "override is trimmed",
    manifest: [],
    messageCount: 4,
    override: "  \n  body {{messageCount}}\n\n ",
  },
  { name: "blank override keeps the default", manifest: [], messageCount: 5, override: "   \n" },
  {
    name: "unknown and spaced names stay",
    manifest: [],
    messageCount: 6,
    override: "{{other}} {{ messageCount }} {{messageCount}} {{x{{messageCount}}",
  },
  {
    name: "a description that looks like a placeholder is not expanded",
    manifest: [
      {
        filename: "odd.md",
        mtimeMs: 1_700_000_000_000,
        description: "{{messageCount}} $& $1 {{existingMemories}}",
      },
    ],
    messageCount: 7,
    override: "{{existingMemories}}|{{messageCount}}",
  },
].map((item) => ({
  ...item,
  expected: buildMemoryExtractionPrompt({
    manifest: item.manifest.map(toEntry),
    messageCount: item.messageCount,
    override: item.override ?? undefined,
  }),
}));

write(join(memoryGolden, "project-memory-extraction.json"), {
  defaultTemplate: DEFAULT_MEMORY_EXTRACTION_PROMPT,
  promptCases,
  eligibility: eligibilityInputs.map(({ messages, ...rest }) => ({ ...rest, messages })),
  sharedConversation,
  schedulerCases,
  manifestCases,
  requestShapes,
});
write(join(policyGolden, "memory-agent-policy.json"), {
  root: policyRoot,
  workingDirectory: "/workspace",
  workspaceRoot: "/workspace",
  catalog,
  cases: policyResults,
});
console.log(
  `prompt ${promptCases.length}, eligibility ${eligibilityInputs.length}, scheduler ${schedulerCases.length}, manifest ${manifestCases.length}, policy ${policyResults.length}, shapes ${requestShapes.length}`,
);
