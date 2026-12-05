#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the project memory prompt goldens (rust-cli crates/memory, slice 2 of specs/fork-rust-project-memory.md).
 *
 * Runs Node's real code: the `# Memory` and `# Memory, notes and feedback` sections, the MEMORY.md index formatter, the
 * request user context announcement (with and without `indexAsContext`), and a seeded corpus for the comment stripper.
 * Writes JSON under packages/rust-cli/crates/memory/tests/golden/ and the prompt text files under
 * packages/rust-cli/prompts/system/ (so the texts are never typed by hand). Rust replays every input
 * (crates/memory/src/index_tests.rs, crates/context/src/project_memory_tests.rs, crates/prompts/src/lib_tests.rs).
 *
 * Run from the repository root:
 *   pnpm exec tsx scripts/rust-cli/project-memory-prompt-goldens.ts
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { composeMemoryGuidanceDefault } from "../../packages/shared/src/system-prompt.ts";
import {
  buildFinishingWorkSection,
  buildMemoryNotesSection,
} from "../../apps/zcode-cli/packages/core/src/context/dynamic-sections.ts";
import { buildMemorySection } from "../../apps/zcode-cli/packages/core/src/context/sections/memory.ts";
import { buildRequestUserContextSection } from "../../apps/zcode-cli/packages/core/src/context/sections/request-user-context.ts";
import { formatProjectMemoryIndexContent } from "../../apps/zcode-cli/packages/core/src/memory/index-content.ts";
import { renderInstructionDelta } from "../../apps/zcode-cli/packages/core/src/context/sections/instruction-files.ts";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "../..");
const golden = join(root, "packages/rust-cli/crates/memory/tests/golden");
const prompts = join(root, "packages/rust-cli/prompts/system");
mkdirSync(golden, { recursive: true });

// Built from a code point so no formatter rewrites it; the generated texts keep Node's own dash.
const DASH = String.fromCharCode(0x2014);
const ROOT = "/data/cli/memories/projects/repo-0123456789abcdef/memory";

function write(path: string, value: unknown): void {
  writeFileSync(path, `${JSON.stringify(value, null, 2)}\n`);
}

// ---------------------------------------------------------------- prompt texts

const guidance = composeMemoryGuidanceDefault("default-index");
const notes = buildMemoryNotesSection().content;
const finishing = buildFinishingWorkSection().content;
writeFileSync(join(prompts, "finishing_work.txt"), `${finishing}\n`);
writeFileSync(join(prompts, "project_memory_guidance.txt"), `${guidance}\n`);
writeFileSync(join(prompts, "project_memory_notes.txt"), `${notes}\n`);

function section(override?: string): string {
  const built = buildMemorySection(ROOT, "default-index", override);
  if (!built) throw new Error("no section");
  return built.content;
}

const sectionCases = [
  { name: "default", override: null as string | null },
  {
    name: "override with the root twice and an unknown name",
    override: "A {{memoryRoot}} B {{memoryRoot}}/x {{other}} {{ memoryRoot }}",
  },
  { name: "override is trimmed", override: "  \n\nbody {{memoryRoot}}\n\n  " },
  { name: "blank override falls back", override: "   \n " },
  { name: "empty override falls back", override: "" },
  {
    name: "override with a word-character name",
    override: "{{memory_root}} {{memoryRoot2}} {{memoryRoot}}",
  },
  {
    name: "override with nested braces",
    override: "{{x{{memoryRoot}} {{{memoryRoot}}} {{memoryRoot}",
  },
  {
    name: "override with the value looking like a placeholder",
    override: "{{memoryRoot}} {{memoryRoot}}",
  },
].map((item) => ({
  ...item,
  root: ROOT,
  content: section(item.override ?? undefined),
}));

write(join(golden, "project-memory-sections.json"), {
  guidanceTemplate: guidance,
  notes,
  finishing,
  sections: sectionCases,
});

// ---------------------------------------------------------------- index formatter

const line = (n: number, width = 12) => `- [Item ${n}](item-${n}.md) ${DASH} ${"x".repeat(width)}`;
const lines = (count: number, make = line) =>
  Array.from({ length: count }, (_, index) => make(index + 1)).join("\n");

interface FormatCase {
  name: string;
  input: string;
}

const formatCases: FormatCase[] = [
  { name: "empty", input: "" },
  { name: "whitespace only", input: "  \n\t \n" },
  { name: "one line", input: `- [A](a.md) ${DASH} hook\n` },
  { name: "no trailing newline", input: `- [A](a.md) ${DASH} hook` },
  { name: "surrounding blank lines", input: "\n\n- [A](a.md)\n\n\n" },
  { name: "front matter", input: "---\nname: x\n---\n- [A](a.md)\n" },
  { name: "front matter then blank lines", input: "---\nname: x\n---\n\n\n- [A](a.md)\n" },
  { name: "front matter with trailing spaces", input: "---  \nname: x\n---   \n- [A](a.md)\n" },
  { name: "front matter closing not at line start", input: "---\nname: x --- y\n- [A](a.md)\n" },
  { name: "front matter only", input: "---\nname: x\n---\n" },
  { name: "unclosed front matter", input: "---\nname: x\n- [A](a.md)\n" },
  { name: "dashes without a newline", input: "---foo\n---\n- A\n" },
  { name: "front matter with blank lines after the opener", input: "---\n\n\nname: x\n---\n- A\n" },
  { name: "front matter not at the start", input: "\n---\nname: x\n---\n- A\n" },
  { name: "front matter closing with CRLF", input: "---\r\nname: x\r\n---\r\n- A\r\n" },
  { name: "comment line", input: "<!-- note -->\n- [A](a.md)\n" },
  { name: "comment only", input: "<!-- note -->\n" },
  { name: "comment only no newline", input: "<!-- note -->" },
  { name: "comment after list item", input: "- [A](a.md)\n<!-- note -->\n- [B](b.md)\n" },
  { name: "comment after blank line", input: "- [A](a.md)\n\n<!-- note -->\n- [B](b.md)\n" },
  { name: "comment indented one space", input: "- [A](a.md)\n\n <!-- note -->\n- [B](b.md)\n" },
  {
    name: "comment indented two spaces in a list",
    input: "- [A](a.md)\n  <!-- note -->\n- [B](b.md)\n",
  },
  {
    name: "comment indented four spaces",
    input: "- [A](a.md)\n\n    <!-- note -->\n- [B](b.md)\n",
  },
  { name: "multi line comment", input: "intro\n\n<!--\nline1\nline2\n-->\n\n- [A](a.md)\n" },
  { name: "comment followed by text on the same line", input: "<!-- a --> tail\n- [A](a.md)\n" },
  { name: "two comments on one line", input: "<!-- a --><!-- b -->\n- [A](a.md)\n" },
  { name: "unclosed comment", input: "- [A](a.md)\n\n<!-- never closed\n- [B](b.md)\n" },
  { name: "nested comment markers", input: "<!-- a <!-- b --> c -->\n- [A](a.md)\n" },
  {
    name: "comment inside a code fence",
    input: "```\n<!-- keep -->\n```\n\n<!-- drop -->\n- [A](a.md)\n",
  },
  {
    name: "comment inside an indented code block",
    input: "para\n\n    <!-- keep -->\n\n<!-- drop -->\n",
  },
  {
    name: "comment inside a blockquote",
    input: "> quote <!-- keep -->\n\n<!-- drop -->\n- [A](a.md)\n",
  },
  { name: "comment inside a paragraph", input: "text <!-- keep --> more\n\n<!-- drop -->\n" },
  { name: "comment right after a paragraph line", input: "text line\n<!-- note -->\nmore\n" },
  {
    name: "html block with a comment inside",
    input: "<div>\n<!-- keep -->\n</div>\n\n<!-- drop -->\n",
  },
  { name: "comment with CRLF", input: "- [A](a.md)\r\n\r\n<!-- note -->\r\n- [B](b.md)\r\n" },
  { name: "CRLF without a comment", input: "- [A](a.md)\r\n- [B](b.md)\r\n" },
  { name: "comment-start dashes", input: "<!--->\n- [A](a.md)\n" },
  { name: "empty comment", input: "<!---->\n- [A](a.md)\n" },
  { name: "link definition", input: "[ref]: http://x.test\n\n<!-- note -->\n- [A][ref]\n" },
  {
    name: "duplicate link definitions",
    input: "[ref]: http://x.test\n\n[ref]: http://y.test\n\n<!-- note -->\n- A\n",
  },
  { name: "definition after a paragraph", input: "para\n[ref]: http://x.test\n\n<!-- note -->\n" },
  { name: "heading and comment", input: "# Index\n<!-- note -->\n- [A](a.md)\n" },
  { name: "setext heading", input: "Title\n-----\n\n<!-- note -->\n- [A](a.md)\n" },
  { name: "thematic break", input: "- [A](a.md)\n\n---\n\n<!-- note -->\n" },
  { name: "tab indented list", input: "-\t[A](a.md)\n\t<!-- in item -->\n<!-- out -->\n" },
  { name: "ordered list", input: "1. one\n   <!-- in item -->\n2. two\n\n<!-- out -->\n" },
  { name: "list then comment at end without newline", input: "- [A](a.md)\n<!-- end -->" },
  {
    name: "comment in the middle of a long list",
    input: `${lines(5)}\n<!-- mid -->\n${lines(5)}\n`,
  },
  { name: "multi-byte text", input: `- [Индекс](a.md) ${DASH} подсказка 日本語 😀\n` },
  { name: "199 lines", input: lines(199) },
  { name: "200 lines", input: lines(200) },
  { name: "200 lines with a trailing newline", input: `${lines(200)}\n` },
  { name: "201 lines", input: lines(201) },
  { name: "201 lines trailing newline", input: `${lines(201)}\n` },
  { name: "202 lines", input: lines(202) },
  { name: "300 lines", input: lines(300) },
  { name: "1000 lines", input: lines(1000) },
  { name: "201 lines with CRLF", input: `${lines(201)}\n`.replace(/\n/g, "\r\n") },
  {
    name: "201 lines with front matter and a comment",
    input: `---\nk: v\n---\n<!-- c -->\n${lines(201)}\n`,
  },
  { name: "25000 units exactly", input: `${"a".repeat(25_000)}` },
  { name: "25001 units", input: `${"a".repeat(25_001)}` },
  { name: "25000 units over many lines", input: padLines(25_000) },
  { name: "25001 units over many lines", input: padLines(25_001) },
  { name: "25000 units after trimming", input: `\n\n${padLines(25_000)}\n\n` },
  { name: "40000 units over many lines", input: padLines(40_000) },
  {
    name: "100 long lines",
    input: lines(100, (n) => `- [Item ${n}](item-${n}.md) ${DASH} ${"y".repeat(400)}`),
  },
  {
    name: "over both caps",
    input: lines(400, (n) => `- [Item ${n}](item-${n}.md) ${DASH} ${"z".repeat(100)}`),
  },
  {
    name: "over both caps with multi-byte",
    input: lines(300, (n) => `- Индекс ${n} ${DASH} ${"ж".repeat(120)}`),
  },
  { name: "one huge line", input: `- ${"w".repeat(60_000)}\n- tail\n` },
  { name: "one huge line BMP multi-byte", input: `- ${"ж".repeat(60_000)}\n- tail\n` },
  { name: "huge first line then many short", input: `${"h".repeat(30_000)}\n${lines(50)}\n` },
  { name: "many short then huge last", input: `${lines(50)}\n${"t".repeat(30_000)}\n` },
  {
    name: "over the cap with comments and front matter",
    input: `---\nk: v\n---\n<!-- c -->\n${padLines(30_000)}\n`,
  },
  { name: "size in kilobytes with a fraction", input: padLines(26_240) },
  { name: "size in kilobytes with a quarter", input: padLines(25_856) },
  { name: "size in kilobytes with three quarters", input: padLines(25_344) },
  { name: "size in megabytes", input: padLines(1_572_864) },
  { name: "megabytes with a quarter", input: padLines(1_310_720) },
  // Round 2 review: inputs whose match depends on text past a 4 KiB or 64 KiB cut (an optional tail before an end anchor, and
  // a negative lookahead that reaches the cut). Each is compared with and without a comment after it.
  ...[4_096, 65_536].flatMap((cut) =>
    [-1, 0, 1].flatMap((shift) => [
      {
        name: `repeated definition with a long title, cut ${cut} shift ${shift}`,
        input: `[a]: x\n\n[a]: y\n "${"z".repeat(cut + shift)}"\n<!-- c -->\n`,
      },
      {
        name: `setext underline followed by spaces to the cut ${cut} shift ${shift}`,
        input: `a\n---${" ".repeat(cut - 5 + shift)}x\n<!-- c -->\n`,
      },
      {
        name: `html block ending near the cut ${cut} shift ${shift}`,
        input: `<div>\n${"x".repeat(cut - 7 + shift)}\n \n  \n<!-- c -->\n`,
      },
      {
        name: `comment after a long paragraph ${cut} shift ${shift}`,
        input: `${"word ".repeat(Math.floor(cut / 5) + shift)}\n<!-- c -->\n`,
      },
    ]),
  ),
  { name: "lines over cap and characters under", input: lines(250, () => "- a") },
];

function padLines(units: number): string {
  // Lines of 39 characters plus the separator, cut to exactly `units` UTF-16 units.
  const out: string[] = [];
  let total = 0;
  let n = 0;
  while (total < units) {
    n += 1;
    const text = `- [Entry ${n}](entry-${n}.md) ${DASH} ${"p".repeat(10)}`;
    out.push(text);
    total += text.length + 1;
  }
  return out.join("\n").slice(0, units);
}

const formatted = formatCases.map((item) => ({
  ...item,
  formatted: formatProjectMemoryIndexContent(item.input),
}));
write(join(golden, "index-format.json"), { cases: formatted });

// ---------------------------------------------------------------- comment stripper corpus

function mulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const fragments = [
  `- [Alpha](alpha.md) ${DASH} hook`,
  `- [Beta](beta.md) ${DASH} hook two`,
  "* star item",
  "+ plus item",
  "1. first",
  "2) second",
  "  - nested item",
  "    - deeper item",
  "\t- tab item",
  "-\ttab after bullet",
  "# Heading",
  "## Sub heading",
  "Setext\n======",
  "Setext two\n------",
  "---",
  "***",
  "___",
  "plain text line",
  "second plain line",
  "> quoted line",
  "> quote <!-- inside quote -->",
  ">> nested quote",
  "    indented code",
  "\tcode with tab",
  "```\nfenced <!-- keep -->\n```",
  "~~~js\ntilde fence\n~~~",
  "```\nunclosed fence",
  "[ref]: http://x.test",
  "[ref]: http://y.test",
  '[other]: <http://z.test> "title"',
  "<!-- comment -->",
  "<!--tight-->",
  "<!-- two -->\n<!-- lines -->",
  "<!--\nmulti\nline\n-->",
  "<!-- unclosed",
  "<!---->",
  "<!--->",
  "<!-- a --> trailing text",
  "text <!-- inline --> text",
  "  <!-- two space -->",
  " <!-- one space -->",
  "   <!-- three space -->",
  "    <!-- four space -->",
  "\t<!-- tab -->",
  "<div>\nblock\n</div>",
  "<div>\n<!-- in div -->\n</div>",
  "<br>",
  "<p>para html</p>",
  "<?php echo 1; ?>",
  "<!DOCTYPE html>",
  "<![CDATA[ x ]]>",
  "<pre>\n<!-- in pre -->\n</pre>",
  "<script>\nvar a = 1;\n</script>",
  '<custom-tag attr="v">',
  "- item\n  <!-- item comment -->",
  "- item\n<!-- after item -->",
  "- item\n\n  <!-- loose item comment -->",
  "1. item\n   <!-- ordered item comment -->",
  "> quote\n<!-- lazy after quote -->",
  "para\n<!-- after para -->\nmore",
  "para\n[ref]: http://x.test",
  "| a | b |\n|---|---|\n| 1 | 2 |",
  "",
  "",
  " ",
  `журнал ${DASH} 日本語 😀`,
];

const SEED = Number(process.env.CORPUS_SEED ?? 20261128);
const COUNT = Number(process.env.CORPUS_COUNT ?? 700);
const rand = mulberry32(SEED);
const corpus: { input: string; formatted: string }[] = [];
for (let index = 0; index < COUNT; index += 1) {
  const count = 1 + Math.floor(rand() * 9);
  const picked = Array.from(
    { length: count },
    () => fragments[Math.floor(rand() * fragments.length)]!,
  );
  const joiner = rand() < 0.5 ? "\n" : rand() < 0.5 ? "\n\n" : "\r\n";
  let input = picked.join(joiner);
  const tail = rand();
  if (tail < 0.5) input += joiner;
  else if (tail < 0.6) input += "\n\n\n";
  if (rand() < 0.1) input = `---\nname: x\n---\n${input}`;
  if (rand() < 0.08) input = `\n\n${input}`;
  corpus.push({ input, formatted: formatProjectMemoryIndexContent(input) });
}
write(join(golden, "index-corpus.json"), { seed: SEED, cases: corpus });

// ---------------------------------------------------------------- announcements

function source(scope: "workspace" | "user", filePath: string, content: string, truncated = false) {
  return {
    scope,
    filePath,
    fileName: filePath.split("/").pop()!,
    content,
    bytesRead: content.length,
    sizeBytes: content.length,
    truncated,
  };
}

function userInstructions(sources: ReturnType<typeof source>[]) {
  const first = sources[0]!;
  return {
    filePath: first.filePath,
    fileName: first.fileName,
    content: first.content,
    bytesRead: first.bytesRead,
    sizeBytes: first.sizeBytes,
    truncated: first.truncated,
    sources,
  };
}

const AGENTS = source("workspace", "/work/repo/AGENTS.md", "Use tabs.\n\nRun the tests.");
const USER = source("user", "/home/u/.zcode/AGENTS.md", "Reply briefly.");
const INDEX = `- [Database test policy](database-test-policy.md) ${DASH} integration tests use the real database`;

const announcementCases = [
  { name: "index only", sources: [], index: INDEX },
  { name: "agents and index", sources: [AGENTS], index: INDEX },
  { name: "user, agents and index", sources: [USER, AGENTS], index: INDEX },
  { name: "agents only", sources: [AGENTS], index: null },
  { name: "empty index", sources: [AGENTS], index: "" },
  { name: "index of comments only", sources: [AGENTS], index: "<!-- nothing -->\n" },
  { name: "index with front matter", sources: [], index: `---\nk: v\n---\n${INDEX}\n` },
  { name: "index with surrounding blank lines", sources: [AGENTS], index: `\n\n${INDEX}\n\n` },
  {
    name: "truncated agents file",
    sources: [source("workspace", "/work/repo/AGENTS.md", "Body", true)],
    index: INDEX,
  },
  { name: "elided index", sources: [AGENTS], index: lines(260) },
].flatMap((item) =>
  [false, true].map((asContext) => {
    const built = buildRequestUserContextSection({
      ...(item.sources.length > 0 ? { userInstructions: userInstructions(item.sources) } : {}),
      ...(item.index === null ? {} : { memoryIndexContent: item.index }),
      memoryRoot: ROOT,
      memoryIndexAsContext: asContext,
    });
    return {
      name: `${item.name}${asContext ? " (index as context)" : ""}`,
      sources: item.sources.map((entry) => ({
        scope: entry.scope,
        filePath: entry.filePath,
        content: entry.content,
        truncated: entry.truncated,
      })),
      index: item.index,
      indexAsContext: asContext,
      root: ROOT,
      content: built ? built.content : null,
      files:
        built?.instructionFiles?.map((file) => ({
          path: file.path,
          type: file.type,
          body: file.body,
        })) ?? null,
    };
  }),
);
write(join(golden, "project-memory-announcement.json"), { cases: announcementCases });

write(join(golden, "instruction-delta.json"), {
  note: "The delta text does not depend on indexAsContext (Node renderInstructionDelta takes no flag).",
  cases: [
    {
      name: "memory index changed after compaction",
      changed: [
        {
          path: `${ROOT}/MEMORY.md`,
          type: "user's auto-memory, persists across conversations",
          body: INDEX,
        },
      ],
      removed: [],
      reason: "compaction",
      content: renderInstructionDelta(
        [
          {
            path: `${ROOT}/MEMORY.md`,
            type: "user's auto-memory, persists across conversations",
            body: INDEX,
            hash: "h",
          },
        ],
        [],
        "compaction",
      ),
    },
    {
      name: "memory index removed",
      changed: [],
      removed: [`${ROOT}/MEMORY.md`],
      reason: "compaction",
      content: renderInstructionDelta([], [`${ROOT}/MEMORY.md`], "compaction"),
    },
  ],
});

console.log(
  `wrote ${formatted.length} format cases, ${corpus.length} corpus cases, ${announcementCases.length} announcements`,
);
