#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the manual /dream goldens (rust-cli, slice 5 of specs/fork-rust-project-memory.md).
 *
 * Runs Node's real code: the dream prompt and its tail, the command parse, the touched-path collector, the session filter, the
 * reply, notification and memory-update texts, the lock marker and the run journal (see the sibling lock-journal module).
 * Writes the prompt texts under packages/rust-cli/prompts/system/ (never typed by hand) and JSON under crates/memory/tests/golden/.
 *
 * Node keeps some of these functions private (the command reply, the notification text). They are loaded through a temporary copy
 * of the file with an extra export line, so the code under test is the real code and nothing is retyped. The copy is removed at
 * the end.
 *
 * Needs the workspace packages that core imports built once (they are git-ignored):
 *   (cd apps/zcode-cli/packages/contracts && pnpm exec tsc)
 *   (cd apps/zcode-cli/packages/dynamic-workflow && node scripts/generate-libs.mjs && pnpm exec tsc)
 * Run from the repository root:
 *   pnpm exec tsx scripts/rust-cli/project-memory-dream-goldens.ts
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DEFAULT_MEMORY_DREAM_PROMPT } from "../../packages/shared/src/system-prompt.ts";
import { buildMemoryDreamPrompt } from "../../apps/zcode-cli/packages/core/src/memory/dream.ts";
import { parseDreamCommand } from "../../apps/zcode-cli/packages/core/src/runtime/helpers/commands.ts";
import {
  loadWithExports,
  memoryGolden,
  prompts,
  root,
  write,
} from "./project-memory-dream-common.ts";
import { journalScenarios } from "./project-memory-dream-journal.ts";
import { lockScenarios } from "./project-memory-dream-lock.ts";
import { textsGolden } from "./project-memory-dream-texts.ts";
import { touchedGolden } from "./project-memory-dream-touched.ts";

mkdirSync(memoryGolden, { recursive: true });

// ---------------------------------------------------------------- prompt texts

const SENTINEL = "\u0001SESSIONS\u0001";
const rendered = buildMemoryDreamPrompt({
  memoryRoot: "{{memoryRoot}}",
  override: "{{memoryRoot}}|{{transcriptRoot}}",
  sessionIds: ["S1", "S2"],
  transcriptRoot: "T",
});
const tailStart = rendered.indexOf("\n\n## Additional context");
const tail = rendered.slice(tailStart);
const sessionsAt = tail.indexOf("Sessions since last consolidation (2):\n");
if (tailStart < 0 || sessionsAt < 0) throw new Error("the dream prompt tail was not found");
// The tail up to the count; the session lines follow it. Nothing is typed here: the text is cut out of Node's own output.
const tailHead = tail.slice(0, sessionsAt + "Sessions since last consolidation (".length);
writeFileSync(join(prompts, "project_memory_dream.txt"), `${DEFAULT_MEMORY_DREAM_PROMPT}\n`);
writeFileSync(
  join(prompts, "project_memory_dream_tail.txt"),
  `${tailHead}{{count}}):\n{{sessions}}\n`,
);
void SENTINEL;

const promptCases = [
  {
    name: "default body, no sessions",
    memoryRoot: "/m/root",
    transcriptRoot: "/t/rollout",
    sessionIds: [] as string[],
  },
  {
    name: "default body, one session",
    memoryRoot: "/m/root",
    transcriptRoot: "/t/rollout",
    sessionIds: ["ses-1"],
  },
  {
    name: "default body, many sessions",
    memoryRoot: "/m/root",
    transcriptRoot: "/t/rollout",
    sessionIds: ["a", "b", "c", "d", "e", "f", "g"],
  },
  {
    name: "values that look like placeholders",
    memoryRoot: "{{transcriptRoot}}",
    transcriptRoot: "{{memoryRoot}}",
    sessionIds: ["{{memoryRoot}}"],
  },
  {
    name: "an override with both placeholders",
    memoryRoot: "/m",
    transcriptRoot: "/t",
    sessionIds: ["x"],
    override: "Dream into {{memoryRoot}} from {{transcriptRoot}} {{unknown}} {{ memoryRoot }}",
  },
  {
    name: "a blank override keeps the default",
    memoryRoot: "/m",
    transcriptRoot: "/t",
    sessionIds: ["x"],
    override: "  \n\t ",
  },
  {
    name: "an override is trimmed",
    memoryRoot: "/m",
    transcriptRoot: "/t",
    sessionIds: ["x"],
    override: "\n  body {{memoryRoot}}  \n",
  },
  {
    name: "an empty override",
    memoryRoot: "/m",
    transcriptRoot: "/t",
    sessionIds: ["x"],
    override: "",
  },
  {
    name: "unicode and dollar signs",
    memoryRoot: "/m/é$&",
    transcriptRoot: "/t/$1",
    sessionIds: ["ü$'"],
    override: "{{memoryRoot}} {{transcriptRoot}}",
  },
];
const promptGolden = promptCases.map((entry) => ({
  ...entry,
  prompt: buildMemoryDreamPrompt(entry),
}));

// ---------------------------------------------------------------- command and reply texts

const commandInputs = [
  "/dream",
  " /dream ",
  "/dream\n",
  "/dream x",
  "/dream\tx",
  "/dream\nmore",
  "/dreamer",
  "/Dream",
  "dream",
  "",
  "/dream/x",
  "/dream  ",
  " /dream",
  "/dream x",
];
const commands = commandInputs.map((input) => ({ input, result: parseDreamCommand(input) }));

const replies = await loadWithExports<{
  formatDreamCommandResponse: (launch: unknown) => string;
}>("runtime/methods/dream.ts", ["formatDreamCommandResponse"]);
const reply = replies.module.formatDreamCommandResponse;
const dreamReplies = {
  usage: reply({ status: "usage-error" }),
  started: reply({ status: "started" }),
  skipped: {
    "memory-disabled": reply({ status: "skipped", reason: "memory-disabled" }),
    "remote-workspace": reply({ status: "skipped", reason: "remote-workspace" }),
    "lock-held": reply({ status: "skipped", reason: "lock-held" }),
    "no-fresh-transcripts": reply({ status: "skipped", reason: "no-fresh-transcripts" }),
    "auto-timing": reply({ status: "skipped", reason: "auto-timing" }),
  },
};
replies.cleanup();
// Each reply is its own text file: the dash in three of them is Node's, and the Rust code includes the files.
const replyFiles: [string, string][] = [
  ["usage", dreamReplies.usage],
  ["started", dreamReplies.started],
  ["skip_disabled", dreamReplies.skipped["memory-disabled"]],
  ["skip_remote", dreamReplies.skipped["remote-workspace"]],
  ["skip_lock", dreamReplies.skipped["lock-held"]],
  ["skip_empty", dreamReplies.skipped["no-fresh-transcripts"]],
];
for (const [name, text] of replyFiles)
  writeFileSync(join(prompts, `project_memory_dream_${name}.txt`), `${text}\n`);

// ---------------------------------------------------------------- write

// The touched paths are the policy crate's rule, so its golden lives there; the session filter stays with the memory crate.
const { touched, ...sessionFilter } = await touchedGolden();
write(join(root, "packages/rust-cli/crates/policy/tests/golden/dream-touched-paths.json"), {
  root: touched.root,
  cases: touched.cases,
});
write(join(memoryGolden, "project-memory-dream.json"), {
  prompts: promptGolden,
  commands,
  replies: dreamReplies,
  ...(await textsGolden()),
  ...sessionFilter,
});
write(join(memoryGolden, "project-memory-dream-lock.json"), { scenarios: await lockScenarios() });
write(join(memoryGolden, "project-memory-dream-journal.json"), {
  scenarios: await journalScenarios(),
});
console.log("dream goldens written");
