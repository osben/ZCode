/**
 * Scenarios of the nested AGENTS.md goldens (generator: nested-agents-md-goldens.ts, spec
 * specs/fork-rust-nested-agents-md.md). Paths are relative to the scenario's temporary root; `$ROOT` stands for it in
 * tool inputs and history text. A file is a string, a list of `[text, repeat]` parts, or raw bytes as hex.
 */
export type FileSpec = string | { parts: [string, number][] } | { hex: string };

/** A history text may need the scenario root (a marker's path is a JSON string, so the root goes in before it). */
export type RootText = string | ((root: string) => string);

export interface HistoryStep {
  id: string;
  name: string;
  input: Record<string, unknown>;
  text: RootText;
  isError?: boolean;
}

export interface CallSpec {
  tool: string;
  input: Record<string, unknown>;
  /** The model-visible text of the result before the reminder is appended (parts keep a large text short). */
  text: string | { parts: [string, number][] };
}

export interface Scenario {
  name: string;
  /** Default linux. darwin runs on the real file system with the platform switched; win32 uses a memory file system. */
  platform?: "linux" | "darwin" | "win32";
  files: Record<string, FileSpec>;
  /** The workspace root, relative to the scenario root. */
  workspace: string;
  /** The live cwd, relative to the scenario root; default the workspace. */
  cwd?: string;
  /** Startup instruction files, relative to the scenario root. */
  rootSources?: string[];
  history?: HistoryStep[];
  /** One or more calls of one batch (they share a reservation and the same history). */
  calls: CallSpec[];
}

export const KIB = 1024;

/** A tool result text that carries a nested reminder for each `[absolute path, bytes]`, as Node writes it. */
export function reminderText(
  base: string,
  files: [string, number][],
  body = "Instructions from: x\nbody",
): RootText {
  return (root) => {
    const markers = files
      .map(
        ([path, bytes]) =>
          `[nested-agents-md path=${JSON.stringify(path.replaceAll("$ROOT", root))} bytes=${bytes}]`,
      )
      .join("\n");
    return `${base}\n\n<system-reminder>\n${markers}\nintro\n${body}\n</system-reminder>`;
  };
}

export const read = (path: string): CallSpec => ({
  tool: "Read",
  input: { file_path: `$ROOT/${path}` },
  text: "1\tsource text",
});

export const simple = (
  name: string,
  files: Record<string, FileSpec>,
  call: CallSpec,
  more: Partial<Scenario> = {},
): Scenario => ({ name, files, workspace: "ws", calls: [call], ...more });

export const PKG = { "ws/pkg/AGENTS.md": "pkg rules\n", "ws/pkg/src/a.ts": "" };

export const scenarios: Scenario[] = [
  // ---- Triggers --------------------------------------------------------------------------------------------------
  simple("Read below a folder with a nested file", PKG, read("ws/pkg/src/a.ts")),
  simple("Edit triggers", PKG, {
    tool: "Edit",
    input: { file_path: "$ROOT/ws/pkg/src/a.ts" },
    text: "The file has been edited",
  }),
  simple("Write of a new file triggers", PKG, {
    tool: "Write",
    input: { file_path: "$ROOT/ws/pkg/new.ts" },
    text: "File written",
  }),
  simple(
    "Read with a relative path resolves against the live cwd",
    PKG,
    { tool: "Read", input: { file_path: "src/a.ts" }, text: "1\tsource text" },
    { cwd: "ws/pkg" },
  ),
  simple("Glob with a directory path", PKG, {
    tool: "Glob",
    input: { path: "$ROOT/ws/pkg/src", pattern: "*.ts" },
    text: "ws/pkg/src/a.ts",
  }),
  simple("Grep with a file path checks its folder", PKG, {
    tool: "Grep",
    input: { path: "$ROOT/ws/pkg/src/a.ts", pattern: "x" },
    text: "No matches found",
  }),
  simple(
    "Glob without a path uses the live cwd",
    PKG,
    { tool: "Glob", input: { pattern: "*.ts" }, text: "a.ts" },
    { cwd: "ws/pkg/src" },
  ),
  simple(
    "Grep with a blank path uses the live cwd",
    PKG,
    { tool: "Grep", input: { path: "   ", pattern: "x" }, text: "No matches found" },
    { cwd: "ws/pkg" },
  ),
  simple(
    "Bash uses the live cwd after the call",
    PKG,
    { tool: "Bash", input: { command: "cd pkg" }, text: "" },
    { cwd: "ws/pkg/src" },
  ),
  simple(
    "Bash with the live cwd at the workspace root finds nothing",
    { ...PKG, "ws/AGENTS.md": "root" },
    { tool: "Bash", input: { command: "ls" }, text: "pkg" },
  ),
  simple(
    "Grep with a path outside the workspace is not stat'ed",
    { ...PKG, "other/AGENTS.md": "outside", "other/x.ts": "" },
    { tool: "Grep", input: { path: "$ROOT/other", pattern: "x" }, text: "No matches found" },
  ),
  simple("Glob with a missing path finds nothing", PKG, {
    tool: "Glob",
    input: { path: "$ROOT/ws/pkg/nope", pattern: "*" },
    text: "No files found",
  }),
  simple(
    "Read outside the workspace",
    { ...PKG, "other/AGENTS.md": "o", "other/x.ts": "" },
    read("other/x.ts"),
  ),
  simple(
    "Read directly in the workspace root",
    { "ws/AGENTS.md": "root", "ws/a.ts": "" },
    read("ws/a.ts"),
  ),
  simple(
    "The workspace root file is not delivered from a deeper read",
    { ...PKG, "ws/AGENTS.md": "root" },
    read("ws/pkg/src/a.ts"),
  ),
  simple("A tool that is not a trigger", PKG, {
    tool: "WebFetch",
    input: { url: "https://example.com" },
    text: "page",
  }),
  simple(
    "A directory named AGENTS.md is not a file",
    { "ws/pkg/AGENTS.md/keep": "", "ws/pkg/src/a.ts": "", "ws/AGENTS.md": "root" },
    read("ws/pkg/src/a.ts"),
  ),

  // ---- Exclusions ------------------------------------------------------------------------------------------------
  simple(
    "A startup source inside the workspace is not delivered, a deeper one is",
    { ...PKG, "ws/pkg/sub/AGENTS.md": "sub rules", "ws/pkg/sub/a.ts": "" },
    read("ws/pkg/sub/a.ts"),
    { rootSources: ["ws/pkg/AGENTS.md"] },
  ),
  simple(
    "The touched file itself is not delivered again, its parents are",
    { ...PKG, "ws/pkg/sub/AGENTS.md": "sub rules" },
    { tool: "Read", input: { file_path: "$ROOT/ws/pkg/sub/AGENTS.md" }, text: "1\tsub rules" },
  ),
  simple(
    "Two levels come root first",
    {
      "ws/pkg/AGENTS.md": "outer",
      "ws/pkg/sub/AGENTS.md": "inner",
      "ws/pkg/sub/a.ts": "",
    },
    read("ws/pkg/sub/a.ts"),
  ),
  simple(
    "Three levels with a gap",
    {
      "ws/a/AGENTS.md": "level one",
      "ws/a/b/c/AGENTS.md": "level three",
      "ws/a/b/c/x.ts": "",
    },
    read("ws/a/b/c/x.ts"),
  ),

  // ---- Reader ----------------------------------------------------------------------------------------------------
  simple(
    "A file of exactly 16 KiB is whole",
    { "ws/pkg/AGENTS.md": { parts: [["a", 16 * KIB]] }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A file of 16 KiB plus one byte is cut with the notice",
    { "ws/pkg/AGENTS.md": { parts: [["a", 16 * KIB + 1]] }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "The cut falls inside a three byte character",
    {
      "ws/pkg/AGENTS.md": {
        parts: [
          ["a", 16 * KIB - 2],
          ["€", 1],
          ["tail", 1],
        ],
      },
      "ws/pkg/a.ts": "",
    },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A file over 4 MiB still loads its first 16 KiB",
    { "ws/pkg/AGENTS.md": { parts: [["0123456\n", 700_000]] }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "CRLF becomes LF and trailing newlines go",
    { "ws/pkg/AGENTS.md": "one\r\ntwo\r\n\r\n\r\n", "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A lone carriage return stays",
    { "ws/pkg/AGENTS.md": "one\rtwo\r\n", "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "Only newlines are trimmed from the end: spaces, U+0085 and a BOM stay",
    { "ws/pkg/AGENTS.md": "\u0085 lead ﻿\n  \u0085  \n\n", "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A UTF-8 BOM stays in the text",
    { "ws/pkg/AGENTS.md": "﻿bom text\n", "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "An empty file is delivered",
    { "ws/pkg/AGENTS.md": "", "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A whitespace-only file is delivered",
    { "ws/pkg/AGENTS.md": "  \n\n", "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "Frontmatter, comments and includes stay text",
    {
      "ws/pkg/AGENTS.md": '---\nglobs: ["a"]\n---\n@./inc.md <!-- c -->\n',
      "ws/pkg/inc.md": "included",
      "ws/pkg/a.ts": "",
    },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "The local file, the rules and the dot zcode file are not read",
    {
      "ws/pkg/AGENTS.local.md": "local",
      "ws/pkg/.zcode/rules/r.md": "rule",
      "ws/pkg/.zcode/AGENTS.md": "dot zcode",
      "ws/pkg/a.ts": "",
    },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A GBK file is decoded",
    { "ws/pkg/AGENTS.md": { hex: "d6d0cec4b9e6d4f20a" }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A GB18030 four byte sequence is decoded",
    { "ws/pkg/AGENTS.md": { hex: "6162813081300a" }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A UTF-16LE file with a BOM is decoded and keeps the BOM character",
    { "ws/pkg/AGENTS.md": { hex: "fffe410042000a00" }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A UTF-16LE file with an odd trailing byte drops it",
    { "ws/pkg/AGENTS.md": { hex: "fffe41004200ff" }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A file with a NUL byte is skipped",
    { "ws/pkg/AGENTS.md": { hex: "6162006364" }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A UTF-8 BOM wins before the binary test",
    { "ws/pkg/AGENTS.md": { hex: "efbbbf6100620a" }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "More than 30 percent control bytes is binary",
    { "ws/pkg/AGENTS.md": { hex: `${"01".repeat(40)}${"61".repeat(60)}` }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "Exactly 30 percent control bytes is text",
    { "ws/pkg/AGENTS.md": { hex: `${"01".repeat(30)}${"61".repeat(70)}` }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "Bytes that are neither UTF-8 nor GBK are skipped",
    { "ws/pkg/AGENTS.md": { hex: "ffff61" }, "ws/pkg/a.ts": "" },
    read("ws/pkg/a.ts"),
  ),
  simple(
    "A reminder tag in the body is escaped",
    {
      "ws/pkg/AGENTS.md":
        "a <system-reminder> b </SYSTEM-REMINDER > c <system-reminders> d <system-reminder\n",
      "ws/pkg/a.ts": "",
    },
    read("ws/pkg/a.ts"),
  ),
];
