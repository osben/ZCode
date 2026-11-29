#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the nested AGENTS.md goldens (specs/fork-rust-nested-agents-md.md).
 *
 * Runs Node's own executor step `appendNestedInstructions` (core `tool/executor/nested-instructions.ts`) for each
 * scenario: the real discovery, the real history probe (`readNestedInstructionHistory`), the real result budget
 * (`resolveFormattedContextBudgetBytes`) and the real file system adapter (win32 scenarios use a memory file system that
 * ignores letter case). It writes packages/rust-cli/crates/context/tests/golden/nested-agents-md.json. Rust replays each
 * scenario (crates/context/src/nested_node_golden_tests.rs) and must end with the same result text.
 *
 * The per-tool result budgets are read from the Node handlers' own `resultBudget` blocks, so a change there changes the
 * golden. `$ROOT` in the file stands for the scenario's root directory (`$ROOTJ`: its JSON-escaped spelling).
 *
 * Run from the repository root:
 *   TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.nested-goldens.json \
 *     pnpm exec tsx scripts/rust-cli/nested-agents-md-goldens.ts
 */
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import * as contracts from "../../apps/zcode-cli/packages/contracts/src/index.ts";
import * as readContract from "../../apps/zcode-cli/packages/contracts/src/tools/read.ts";
import { createNodeFileSystemAdapter } from "../../apps/zcode-cli/packages/adapters/src/fs/index.ts";
import { readNestedInstructionHistory } from "../../apps/zcode-cli/packages/core/src/context/nested-instructions/history.ts";
import { NestedInstructionTracker } from "../../apps/zcode-cli/packages/core/src/context/nested-instructions/tracker.ts";
import { appendNestedInstructions } from "../../apps/zcode-cli/packages/core/src/tool/executor/nested-instructions.ts";
import {
  scenarios,
  type CallSpec,
  type FileSpec,
  type HistoryStep,
  type RootText,
  type Scenario,
} from "./nested-agents-md-scenarios.ts";
import { historyScenarios } from "./nested-agents-md-scenarios-history.ts";

const here = dirname(fileURLToPath(import.meta.url));
const nodeRoot = join(here, "../../apps/zcode-cli/packages/core/src/tool/handlers");

// ---- Result budgets: read from the handlers ------------------------------------------------------------------------

function evaluate(expression: string, source: string): number {
  const cleaned = expression.trim();
  const numeric = cleaned.replace(/(?<=\d)_(?=\d)/g, "");
  if (/^[\d*+\s]+$/.test(numeric)) return Function(`return (${numeric})`)() as number;
  const local = new RegExp(`const ${cleaned}\\s*=\\s*([^;]+);`).exec(source);
  if (local?.[1]) return evaluate(local[1], source);
  const exported = ({ ...contracts, ...readContract } as Record<string, unknown>)[cleaned];
  if (typeof exported === "number") return exported;
  throw new Error(`cannot resolve ${expression}`);
}

function budgetOf(file: string): number {
  const source = readFileSync(join(nodeRoot, file), "utf8");
  const block = /resultBudget:\s*\{([^}]*?)(?:preview|strategy)/s.exec(source);
  if (!block?.[1]) throw new Error(`no resultBudget in ${file}`);
  const field = (name: string) => {
    const match = new RegExp(`${name}:\\s*([^,\\n]+),`).exec(block[1] ?? "");
    if (!match?.[1]) throw new Error(`no ${name} in ${file}`);
    return evaluate(match[1], source);
  };
  return Math.min(field("maxInlineBytes"), field("maxModelBytes"));
}

const budgets: Record<string, number> = {
  Read: budgetOf("read.ts"),
  Edit: budgetOf("edit.ts"),
  Write: budgetOf("write.ts"),
  Glob: budgetOf("glob.ts"),
  Grep: budgetOf("grep.ts"),
  Bash: budgetOf("bash.ts"),
};
/** Node `DEFAULT_RESULT_BUDGET` (`tool/executor/result-serialization.ts`). */
const DEFAULT_BUDGET = 100_000;

// ---- File systems ---------------------------------------------------------------------------------------------------

function fileBytes(spec: FileSpec): Buffer {
  if (typeof spec === "string") return Buffer.from(spec, "utf8");
  if ("hex" in spec) return Buffer.from(spec.hex, "hex");
  return Buffer.concat(spec.parts.map(([text, count]) => Buffer.from(text.repeat(count), "utf8")));
}

/** Windows scenarios: a memory file system, case-insensitive, UTF-8 only (the adapter's plain path). */
function memoryFileSystem(files: Map<string, Buffer>) {
  const key = (path: string) => path.replaceAll("/", "\\").replace(/\\+$/, "").toLowerCase();
  return {
    async stat(request: { path: string }) {
      const wanted = key(request.path);
      const file = files.get(wanted);
      if (file) return { path: request.path, kind: "file" as const, sizeBytes: file.byteLength };
      if ([...files.keys()].some((name) => name.startsWith(`${wanted}\\`))) {
        return { path: request.path, kind: "directory" as const, sizeBytes: 0 };
      }
      throw contracts.createFileSystemError({
        code: "not_found",
        path: request.path,
        message: "missing",
      });
    },
    async readTextFile(request: { path: string; maxBytes?: number }) {
      const file = files.get(key(request.path));
      if (!file) {
        throw contracts.createFileSystemError({
          code: "not_found",
          path: request.path,
          message: "missing",
        });
      }
      const text = file.toString("utf8").replaceAll("\r\n", "\n");
      return {
        path: request.path,
        content: text,
        encoding: "utf8" as const,
        bytesRead: file.byteLength,
        sizeBytes: file.byteLength,
        truncated: false,
      };
    },
  };
}

// ---- Running a scenario ---------------------------------------------------------------------------------------------

const WINDOWS_ROOT = "C:\\r";
/** A fixed root: the reminder carries absolute paths, so its size (and a budget edge) depends on the root length. */
const POSIX_ROOT = "/tmp/nested-goldens";

function callText(call: CallSpec): string {
  if (typeof call.text === "string") return call.text;
  return call.text.parts.map(([text, count]) => text.repeat(count)).join("");
}

function expandRoot(value: unknown, root: string): unknown {
  if (typeof value === "string") return value.replaceAll("$ROOT", root);
  if (Array.isArray(value)) return value.map((item) => expandRoot(item, root));
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value).map(([name, item]) => [name, expandRoot(item, root)]),
    );
  }
  return value;
}

function rootText(text: RootText, root: string): string {
  return typeof text === "function" ? text(root) : text.replaceAll("$ROOT", root);
}

/** The text with the root written back as a placeholder: the JSON-escaped spelling first. */
function unroot(text: string, root: string): string {
  const escaped = JSON.stringify(root).slice(1, -1);
  const once = escaped === root ? text : text.replaceAll(escaped, "$ROOTJ");
  return once.replaceAll(root, "$ROOT");
}

function historyEntries(steps: HistoryStep[], root: string) {
  const entries: { message: Record<string, unknown> }[] = [];
  for (const step of steps) {
    entries.push({
      message: {
        role: "assistant",
        content: "",
        toolCalls: [{ id: step.id, name: step.name, input: expandRoot(step.input, root) }],
      },
    });
    entries.push({
      message: {
        role: "tool",
        toolCallId: step.id,
        content: rootText(step.text, root),
        isError: step.isError === true,
      },
    });
  }
  return entries;
}

async function run(scenario: Scenario) {
  const platform = scenario.platform ?? "linux";
  const windows = platform === "win32";
  const root = windows ? WINDOWS_ROOT : POSIX_ROOT;
  if (!windows) rmSync(root, { recursive: true, force: true });
  const sep = windows ? "\\" : "/";
  const abs = (relative: string) => `${root}${sep}${relative.replaceAll("/", sep)}`;
  const memory = new Map<string, Buffer>();
  try {
    for (const [path, spec] of Object.entries(scenario.files)) {
      if (windows) {
        memory.set(abs(path).replaceAll("/", "\\").toLowerCase(), fileBytes(spec));
      } else {
        mkdirSync(dirname(join(root, path)), { recursive: true });
        writeFileSync(join(root, path), fileBytes(spec));
      }
    }
    const workspace = abs(scenario.workspace);
    const cwd = abs(scenario.cwd ?? scenario.workspace);
    const entries = historyEntries(scenario.history ?? [], root);
    const tracker = new NestedInstructionTracker();
    const fileSystemPort = windows ? memoryFileSystem(memory) : createNodeFileSystemAdapter();
    const real = process.platform;
    Object.defineProperty(process, "platform", { value: platform, configurable: true });
    const results: { call: CallSpec; text: string; expected: string }[] = [];
    try {
      for (const call of scenario.calls) {
        const deps = {
          nestedInstructions: {
            priorityFiles: ["AGENTS.md"],
            rootSourcePaths: (scenario.rootSources ?? []).map(abs),
            readHistory: () =>
              readNestedInstructionHistory(entries as never, process.platform, cwd),
            tracker,
          },
          fileSystemPort,
          getWorkingDirectory: () => cwd,
          getWorkspaceRoot: () => workspace,
          logger: undefined,
        };
        const budget = budgets[call.tool] ?? DEFAULT_BUDGET;
        const entry = {
          metadata: { name: call.tool },
          resultBudget: { maxInlineBytes: budget, maxModelBytes: budget, strategy: "truncate" },
        };
        const text = callText(call);
        const bytes = Buffer.byteLength(text, "utf8");
        const serialization = {
          content: text,
          modelContent: text,
          originalBytes: bytes,
          returnedBytes: bytes,
          truncated: false,
          budgetStrategy: "truncate",
        };
        const input = expandRoot(call.input, root);
        const out = await appendNestedInstructions(
          deps as never,
          input,
          {},
          entry as never,
          serialization as never,
          undefined,
        );
        results.push({ call, text, expected: out.content });
      }
    } finally {
      Object.defineProperty(process, "platform", { value: real, configurable: true });
    }
    return {
      name: scenario.name,
      platform,
      files: scenario.files,
      workspace: scenario.workspace,
      cwd: scenario.cwd ?? scenario.workspace,
      rootSources: scenario.rootSources ?? [],
      history: (scenario.history ?? []).map((step) => ({
        id: step.id,
        name: step.name,
        input: step.input,
        text: unroot(rootText(step.text, root), root),
        isError: step.isError === true,
      })),
      calls: results.map(({ call, text, expected }) => ({
        tool: call.tool,
        input: call.input,
        text: call.text,
        // Node appends the reminder to the result text after a blank line; null when nothing was appended.
        reminder: expected === text ? null : unroot(expected.slice(text.length + 2), root),
      })),
    };
  } finally {
    if (!windows) rmSync(root, { recursive: true, force: true });
  }
}

const cases = [];
for (const scenario of [...scenarios, ...historyScenarios]) cases.push(await run(scenario));

const out = join(here, "../../packages/rust-cli/crates/context/tests/golden/nested-agents-md.json");
// Non-ASCII characters are written as escapes, so that the file is plain ASCII.
const json = JSON.stringify({ budgets, defaultBudget: DEFAULT_BUDGET, cases }, null, 2).replace(
  /[\u0080-\uffff]/g,
  (char) => `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`,
);
writeFileSync(out, `${json}\n`);
console.log(`wrote ${cases.length} cases to ${out}`);
console.log(`budgets ${JSON.stringify(budgets)}`);
