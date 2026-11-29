/**
 * The seeded corpus of the project memory write boundary goldens (see project-memory-write-goldens.ts): generated front
 * matters biased to what a model writes (Latin, Cyrillic, CJK and emoji descriptions of 8 to 300 units, quoted and plain,
 * existing origins of every kind), run through Node's real stamp. The seed is fixed, so a rerun writes the same cases.
 */
import { ch } from "./project-memory-write-permission.ts";
import { SESSION, STAMP_ROOT, stamp, type StampCase } from "./project-memory-write-stamps.ts";

function prng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const random = prng(20261128);
const pick = <T>(items: readonly T[]): T => items[Math.floor(random() * items.length)]!;
const chance = (p: number) => random() < p;

const latin = [
  "build",
  "output",
  "quiet",
  "user",
  "prefers",
  "short",
  "answers",
  "the",
  "project",
  "uses",
  "pnpm",
  "and",
  "never",
  "yarn",
  "tests",
  "run",
  "with",
  "vitest",
  "deploy",
  "staging",
  "branch",
  "review",
  "before",
  "merge",
  "release",
  "notes",
  "API",
  "token",
  "cache",
  "queue",
];
const cyrillic = [
  "всегда",
  "отвечать",
  "по-русски",
  "простыми",
  "словами",
  "проект",
  "тесты",
  "запуск",
  "без",
  "лишних",
  "пояснений",
  "эмодзи",
  "релиз",
  "ветка",
];
const cjk = ["记住", "规则", "用户", "偏好", "简短", "回答", "项目", "构建"];
const emoji = ["😀", "🚀", "✅", "🤖"];
const specials = [
  "C#",
  "it's",
  'say "hi"',
  "a:b",
  "x - y",
  "100%",
  "`code`",
  "{braces}",
  "*star*",
  "50/50",
  "a=b",
  "a,b",
  "(note)",
  "v1.2.3",
  "2026-11-28",
  "path/to/file.ts",
  "e.g.",
  "[[link]]",
  "<tag>",
  "a\\b",
  "x&y",
  "what?",
  "wow!",
  "~tilde",
  "a|b",
  "@mention",
  "$HOME",
  "a;b",
  "-dash",
  "café",
];
const trouble = [" #tag", ": x", "key: value", " - item"];

type Mix = "latin" | "cyrillic" | "cjk" | "emoji" | "mixed";

function words(lengthTarget: number, mix: Mix): string {
  const parts: string[] = [];
  let length = 0;
  while (length < lengthTarget) {
    let word: string;
    const m = mix === "mixed" ? pick(["latin", "cyrillic", "cjk", "emoji"] as const) : mix;
    if (chance(0.12)) word = pick(specials);
    else if (m === "latin") word = pick(latin);
    else if (m === "cyrillic") word = pick(cyrillic);
    else if (m === "cjk") word = pick(cjk);
    else word = chance(0.5) ? pick(emoji) : pick(latin);
    parts.push(word);
    length += word.length + 1;
  }
  return parts.join(" ");
}

function quoteValue(text: string, style: "plain" | "single" | "double"): string {
  if (style === "plain") return text;
  if (style === "single") return `'${text.replace(/'/g, "''")}'`;
  return `"${text.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
}

export const corpus: StampCase[] = [];
for (let n = 0; n < 420; n++) {
  const exotic: string[] = [];
  const mix = pick(["latin", "latin", "cyrillic", "cjk", "emoji", "mixed"] as const);
  const target = pick([8, 20, 40, 60, 66, 70, 80, 100, 150, 220, 300]);
  let text = words(target, mix);
  if (chance(0.06)) {
    text = `${text}${pick(trouble)}`;
    exotic.push("trouble fragment");
  }
  const style = pick(["plain", "plain", "plain", "single", "double"] as const);
  if (style === "plain" && /^[\s,[\]{}#&*!|>'"%@`?:-]/.test(text)) text = `x ${text}`;
  const eol = pick(["\n", "\n", "\n", "\n", "\r\n", "mixed", "bom"] as const);
  const nl = eol === "\r\n" ? "\r\n" : "\n";
  if (eol === "mixed" || eol === "bom") exotic.push(eol);
  const indent = chance(0.85) ? "  " : pick(["    ", " ", "\t", "   "]);
  if (indent !== "  ") exotic.push("indent");
  const originKind = pick([
    "none",
    "none",
    "none",
    "none",
    "none",
    "present",
    "emptySingle",
    "emptyDouble",
    "emptyPlain",
    "null",
    "number",
  ] as const);
  if (originKind === "null" || originKind === "number") exotic.push("origin kind");
  const nodeKind = pick(["none", "none", "none", "memory", "other"] as const);
  const metaLines: string[] = [];
  metaLines.push(`${indent}type: ${pick(["user", "feedback", "project", "reference"])}`);
  if (chance(0.15)) metaLines.push(`${indent}created: 2026-11-${10 + Math.floor(random() * 18)}`);
  if (chance(0.1))
    metaLines.push(`${indent}source: ${pick(["chat", "review", "'quoted'", '"dq"'])}`);
  const originLine = {
    none: null,
    present: `${indent}originSessionId: sess_${Math.floor(random() * 1e9).toString(16)}`,
    emptySingle: `${indent}originSessionId: ''`,
    emptyDouble: `${indent}originSessionId: ""`,
    emptyPlain: `${indent}originSessionId:`,
    null: `${indent}originSessionId: null`,
    number: `${indent}originSessionId: 42`,
  }[originKind];
  if (originLine) metaLines.splice(chance(0.7) ? metaLines.length : 0, 0, originLine);
  if (nodeKind === "memory")
    metaLines.splice(chance(0.5) ? 0 : metaLines.length, 0, `${indent}node_type: memory`);
  if (nodeKind === "other")
    metaLines.splice(chance(0.5) ? 0 : metaLines.length, 0, `${indent}node_type: other`);
  const order = chance(0.9) ? "standard" : "metadataFirst";
  if (order !== "standard") exotic.push("order");
  const nameLine = `name: ${pick(["fact", "user-role", "feedback-testing", "project-freeze", "reference-linear"])}-${n}`;
  const descLine = `description: ${quoteValue(text, style)}`;
  let lines =
    order === "standard"
      ? [nameLine, descLine, "metadata:", ...metaLines]
      : ["metadata:", ...metaLines, nameLine, descLine];
  if (chance(0.08)) lines = lines.filter((line) => !line.startsWith("description:"));
  const opening = eol === "bom" ? `${ch(0xfeff)}---` : "---";
  const bodyKind = pick(["short", "short", "empty", "rule", "none"] as const);
  const body = { short: "\nBody text.\n", empty: "\n", rule: "\nIntro\n\n---\n\nMore\n", none: "" }[
    bodyKind
  ];
  const content =
    eol === "mixed"
      ? `${opening}\n${lines.join("\r\n")}\r\n---${body.replace(/\n/g, "\r\n")}`
      : `${opening}${nl}${lines.join(nl)}${nl}---${body.replace(/\n/g, nl)}`;
  const filePath = chance(0.9)
    ? `${STAMP_ROOT}/corpus-${n}.md`
    : `${STAMP_ROOT}/sub/corpus-${n}.md`;
  const sessionId = pick([
    SESSION,
    "sess_abc123",
    "019e5d3a-7b1c-7f20-9a11-0123456789ab",
    "1234",
    "no",
  ]);
  corpus.push(
    stamp(`corpus ${n}`, exotic.length === 0 ? "model" : "exotic", content, {
      filePath,
      sessionId,
    }),
  );
}
