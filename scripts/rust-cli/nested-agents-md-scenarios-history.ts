/**
 * The history, budget, batch and Windows scenarios of the nested AGENTS.md goldens (the first part is
 * nested-agents-md-scenarios.ts; generator: nested-agents-md-goldens.ts).
 */
import {
  KIB,
  PKG,
  read,
  reminderText,
  simple,
  type Scenario,
} from "./nested-agents-md-scenarios.ts";

export const historyScenarios: Scenario[] = [
  // ---- History: dedupe -------------------------------------------------------------------------------------------
  simple(
    "A marker in a visible result is delivered already",
    { ...PKG, "ws/pkg/sub/AGENTS.md": "sub rules", "ws/pkg/sub/a.ts": "" },
    read("ws/pkg/sub/a.ts"),
    {
      history: [
        {
          id: "h1",
          name: "Read",
          input: { file_path: "$ROOT/ws/pkg/src/a.ts" },
          text: reminderText("1\tx", [["$ROOT/ws/pkg/AGENTS.md", 10]]),
        },
      ],
    },
  ),
  simple("A full Read of the file is delivered already", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT/ws/pkg/AGENTS.md" },
        text: "1\tpkg rules",
      },
    ],
  }),
  simple(
    "A full Read with a relative path is keyed against the live cwd",
    PKG,
    read("ws/pkg/src/a.ts"),
    {
      cwd: "ws/pkg",
      history: [
        { id: "h1", name: "Read", input: { file_path: "AGENTS.md" }, text: "1\tpkg rules" },
      ],
    },
  ),
  simple("A range Read does not count", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT/ws/pkg/AGENTS.md", offset: 1, limit: 5 },
        text: "1\tpkg rules",
      },
    ],
  }),
  simple("A Read with null offset and limit counts", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT/ws/pkg/AGENTS.md", offset: null, limit: null },
        text: "1\tpkg rules",
      },
    ],
  }),
  simple("A failed Read does not count", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT/ws/pkg/AGENTS.md" },
        text: "1\tpkg rules",
        isError: true,
      },
    ],
  }),
  simple("The unchanged stub does not count", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT/ws/pkg/AGENTS.md" },
        text: `Wasted call ${String.fromCharCode(0x2014)} file unchanged since your last Read. Refer to that earlier tool_result instead.`,
      },
    ],
  }),
  simple("A Read result without a numbered body does not count", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT/ws/pkg/AGENTS.md" },
        text: "Warning: the file exists but the contents are empty.",
      },
    ],
  }),
  simple("A Write of the file does not count", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Write",
        input: { file_path: "$ROOT/ws/pkg/AGENTS.md" },
        text: "File written",
      },
    ],
  }),
  simple("An error result with a marker does not count", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Bash",
        input: { command: "x" },
        text: reminderText("out", [["$ROOT/ws/pkg/AGENTS.md", 10]]),
        isError: true,
      },
    ],
  }),
  simple("Marker text inside a file body does not count", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Bash",
        input: { command: "cat x" },
        text: (root) =>
          "<system-reminder>\nnot a marker\n" +
          `[nested-agents-md path=${JSON.stringify(`${root}/ws/pkg/AGENTS.md`)} bytes=10]\n</system-reminder>`,
      },
    ],
  }),
  simple(
    "A marker with a quote and a backslash in the path round-trips",
    { 'ws/we"ird\\dir/AGENTS.md': "weird", 'ws/we"ird\\dir/a.ts': "" },
    { tool: "Read", input: { file_path: '$ROOT/ws/we"ird\\dir/a.ts' }, text: "1\tx" },
    {
      history: [
        {
          id: "h1",
          name: "Read",
          input: { file_path: "$ROOT/ws/other.ts" },
          text: reminderText("1\tx", [['$ROOT/ws/we"ird\\dir/AGENTS.md', 5]]),
        },
      ],
    },
  ),
  simple("On darwin a marker with another letter case counts", PKG, read("ws/pkg/src/a.ts"), {
    platform: "darwin",
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT/ws/x.ts" },
        text: reminderText("1\tx", [["$ROOT/WS/PKG/agents.md", 10]]),
      },
    ],
  }),
  simple(
    "On linux a marker with another letter case does not count",
    PKG,
    read("ws/pkg/src/a.ts"),
    {
      history: [
        {
          id: "h1",
          name: "Read",
          input: { file_path: "$ROOT/ws/x.ts" },
          text: reminderText("1\tx", [["$ROOT/WS/PKG/agents.md", 10]]),
        },
      ],
    },
  ),

  // ---- Budget ----------------------------------------------------------------------------------------------------
  simple("Visible nested bytes at the 64 KiB cap deliver nothing", PKG, read("ws/pkg/src/a.ts"), {
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT/ws/x.ts" },
        text: reminderText("1\tx", [
          ["$ROOT/ws/other/AGENTS.md", 40 * KIB],
          ["$ROOT/ws/other2/AGENTS.md", 24 * KIB],
        ]),
      },
    ],
  }),
  simple(
    "A file that cannot fit the context budget is not read; a smaller one fits",
    {
      "ws/pkg/AGENTS.md": { parts: [["a", 16 * KIB]] },
      "ws/pkg/small/AGENTS.md": "small",
      "ws/pkg/small/a.ts": "",
    },
    read("ws/pkg/small/a.ts"),
    {
      history: [
        {
          id: "h1",
          name: "Read",
          input: { file_path: "$ROOT/ws/x.ts" },
          text: reminderText("1\tx", [["$ROOT/ws/other/AGENTS.md", 50 * KIB]]),
        },
      ],
    },
  ),
  simple(
    "Deeper files are kept first when only one fits the result budget",
    {
      "ws/pkg/AGENTS.md": { parts: [["o", 9000]] },
      "ws/pkg/sub/AGENTS.md": { parts: [["i", 9000]] },
      "ws/pkg/sub/a.ts": "",
    },
    {
      tool: "Grep",
      input: { path: "$ROOT/ws/pkg/sub", pattern: "x" },
      text: { parts: [["m", 5000]] },
    },
  ),
  simple(
    "Both fit a larger result budget",
    {
      "ws/pkg/AGENTS.md": { parts: [["o", 9000]] },
      "ws/pkg/sub/AGENTS.md": { parts: [["i", 9000]] },
      "ws/pkg/sub/a.ts": "",
    },
    {
      tool: "Glob",
      input: { path: "$ROOT/ws/pkg/sub", pattern: "*" },
      text: { parts: [["m", 5000]] },
    },
  ),
  simple("A result that leaves too little room is returned unchanged", PKG, {
    tool: "Grep",
    input: { path: "$ROOT/ws/pkg", pattern: "x" },
    text: { parts: [["m", 19_900]] },
  }),
  simple("A result that fills its budget is returned unchanged and nothing is read", PKG, {
    tool: "Grep",
    input: { path: "$ROOT/ws/pkg", pattern: "x" },
    text: { parts: [["m", 20_000]] },
  }),
  // The reminder of a one byte file at /tmp/nested-goldens/ws/pkg is 382 bytes, so a Grep result of 19616 bytes
  // (20000 - 2 - 382) fits exactly and one byte more does not.
  simple(
    "A result that fits exactly gets its reminder",
    { "ws/pkg/AGENTS.md": "a", "ws/pkg/x.ts": "" },
    {
      tool: "Grep",
      input: { path: "$ROOT/ws/pkg", pattern: "x" },
      text: { parts: [["m", 19_616]] },
    },
  ),
  simple(
    "A result one byte over the edge is returned unchanged",
    { "ws/pkg/AGENTS.md": "a", "ws/pkg/x.ts": "" },
    {
      tool: "Grep",
      input: { path: "$ROOT/ws/pkg", pattern: "x" },
      text: { parts: [["m", 19_617]] },
    },
  ),
  simple(
    "Bash has a 30000 byte budget",
    { "ws/pkg/AGENTS.md": "a", "ws/pkg/x.ts": "" },
    { tool: "Bash", input: { command: "ls" }, text: { parts: [["m", 29_616]] } },
    { cwd: "ws/pkg" },
  ),
  simple(
    "Bash one byte over the edge",
    { "ws/pkg/AGENTS.md": "a", "ws/pkg/x.ts": "" },
    { tool: "Bash", input: { command: "ls" }, text: { parts: [["m", 29_617]] } },
    { cwd: "ws/pkg" },
  ),
  simple(
    "An empty tool result still gets the reminder after the separator",
    { "ws/pkg/AGENTS.md": "a", "ws/pkg/x.ts": "" },
    { tool: "Bash", input: { command: "true" }, text: "" },
    { cwd: "ws/pkg" },
  ),
  simple("Read has a 256 KiB budget", PKG, {
    tool: "Read",
    input: { file_path: "$ROOT/ws/pkg/src/a.ts" },
    text: {
      parts: [
        ["1\t", 1],
        ["m", 200_000],
      ],
    },
  }),
  // 20 tags: 340 bytes of body, 60 more once escaped. The reminder is 783 bytes, 723 unescaped.
  simple(
    "The escape adds to the measured size: this result fits",
    { "ws/pkg/AGENTS.md": "<system-reminder>".repeat(20), "ws/pkg/x.ts": "" },
    {
      tool: "Grep",
      input: { path: "$ROOT/ws/pkg", pattern: "x" },
      text: { parts: [["m", 19_215]] },
    },
  ),
  simple(
    "The escape adds to the measured size: this result does not",
    { "ws/pkg/AGENTS.md": "<system-reminder>".repeat(20), "ws/pkg/x.ts": "" },
    {
      tool: "Grep",
      input: { path: "$ROOT/ws/pkg", pattern: "x" },
      text: { parts: [["m", 19_216]] },
    },
  ),
  simple(
    "Truncation notices count in the measured size",
    { "ws/pkg/AGENTS.md": { parts: [["a", 17 * KIB]] }, "ws/pkg/x.ts": "" },
    { tool: "Grep", input: { path: "$ROOT/ws/pkg", pattern: "x" }, text: { parts: [["m", 3000]] } },
  ),

  // ---- One batch -------------------------------------------------------------------------------------------------
  {
    name: "Two calls of a batch deliver a shared file once",
    files: { ...PKG, "ws/pkg/src/b.ts": "" },
    workspace: "ws",
    calls: [read("ws/pkg/src/a.ts"), read("ws/pkg/src/b.ts")],
  },
  {
    name: "A second call delivers the file the first one did not",
    files: { ...PKG, "ws/pkg/sub/AGENTS.md": "inner", "ws/pkg/sub/a.ts": "" },
    workspace: "ws",
    calls: [read("ws/pkg/src/a.ts"), read("ws/pkg/sub/a.ts")],
  },
  {
    name: "The batch reservation counts against the 64 KiB cap",
    files: {
      "ws/a/AGENTS.md": { parts: [["a", 16 * KIB]] },
      "ws/b/AGENTS.md": { parts: [["b", 16 * KIB]] },
      "ws/c/AGENTS.md": { parts: [["c", 16 * KIB]] },
      "ws/d/AGENTS.md": { parts: [["d", 16 * KIB]] },
      "ws/e/AGENTS.md": { parts: [["e", 16 * KIB]] },
      "ws/a/x.ts": "",
      "ws/b/x.ts": "",
      "ws/c/x.ts": "",
      "ws/d/x.ts": "",
      "ws/e/x.ts": "",
    },
    workspace: "ws",
    calls: [
      read("ws/a/x.ts"),
      read("ws/b/x.ts"),
      read("ws/c/x.ts"),
      read("ws/d/x.ts"),
      read("ws/e/x.ts"),
    ],
  },

  // ---- Windows (root C:\r, a memory file system that ignores letter case) ---------------------------------------
  {
    name: "win32: a read with other letter case delivers the file under its own spelling",
    platform: "win32",
    files: { "ws/pkg/AGENTS.md": "win rules\r\n", "ws/pkg/src/a.ts": "" },
    workspace: "ws",
    calls: [{ tool: "Read", input: { file_path: "$ROOT\\WS\\Pkg\\src\\a.ts" }, text: "1\tx" }],
  },
  {
    name: "win32: a Git Bash spelling of a full Read counts as delivered",
    platform: "win32",
    files: { "ws/pkg/AGENTS.md": "win rules", "ws/pkg/src/a.ts": "" },
    workspace: "ws",
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "/c/r/ws/pkg/AGENTS.md" },
        text: "1\twin rules",
      },
    ],
    calls: [{ tool: "Read", input: { file_path: "$ROOT\\ws\\pkg\\src\\a.ts" }, text: "1\tx" }],
  },
  {
    name: "win32: a marker with another letter case counts as delivered",
    platform: "win32",
    files: { "ws/pkg/AGENTS.md": "win rules", "ws/pkg/src/a.ts": "" },
    workspace: "ws",
    history: [
      {
        id: "h1",
        name: "Read",
        input: { file_path: "$ROOT\\x.ts" },
        text: reminderText("1\tx", [["$ROOT\\PKG\\agents.md", 9]]),
      },
    ],
    calls: [{ tool: "Read", input: { file_path: "$ROOT\\ws\\pkg\\src\\a.ts" }, text: "1\tx" }],
  },
];
