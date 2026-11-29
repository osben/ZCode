// Neutral messages, the eligibility cases and the scheduler scripts of the extraction goldens, run through Node's real code.
import {
  createMemoryExtractionScheduler,
  evaluateMemoryExtraction,
  type MemoryExtractionExecutionStatus,
  type MemoryExtractionSnapshot,
} from "../../apps/zcode-cli/packages/core/src/memory/extraction.ts";
import { MEMORY_ROOT, WORKSPACE } from "./project-memory-extraction-common.ts";

// ---------------------------------------------------------------- eligibility

interface NeutralMessage {
  id: string;
  kind: "user" | "assistant" | "hidden" | "interrupt";
  texts?: string[];
  synthetic?: boolean;
  modelOnly?: boolean;
  tools?: {
    tool: "Write" | "Edit";
    file_path: string;
    status: "pending" | "error" | "completed";
  }[];
}

const SESSION = "memory-extraction";
function nodeMessage(message: NeutralMessage) {
  const id = message.id;
  const base = {
    id,
    sessionID: SESSION,
    time: { created: 1 },
    agent: "zcode-agent",
    model: { providerID: "p", modelID: "m" },
  };
  if (message.kind === "assistant") {
    return {
      info: { ...base, role: "assistant" },
      parts: (message.tools ?? []).map((tool, index) => ({
        id: `${id}-${index}`,
        sessionID: SESSION,
        messageID: id,
        type: "tool",
        callID: `${id}-call-${index}`,
        tool: tool.tool,
        state:
          tool.status === "pending"
            ? { status: "pending", input: { file_path: tool.file_path }, raw: "" }
            : tool.status === "error"
              ? {
                  status: "error",
                  input: { file_path: tool.file_path },
                  error: "x",
                  time: { start: 1, end: 2 },
                }
              : {
                  status: "completed",
                  input: { file_path: tool.file_path },
                  output: "ok",
                  title: "t",
                  metadata: {},
                  time: { start: 1, end: 2 },
                },
      })),
    };
  }
  const hidden = message.kind === "hidden" || message.kind === "interrupt";
  const source = message.kind === "interrupt" ? "interrupt_marker" : "environment";
  const info: Record<string, unknown> = {
    ...base,
    role: "user",
    synthetic: hidden ? true : message.synthetic,
    visibility: hidden || message.modelOnly ? "model-only" : undefined,
  };
  if (hidden) {
    info.semantics = {
      origin: "agent_runtime",
      kind: "system_reminder",
      source,
      uiVisibility: "hidden",
      providerVisibility: "visible",
      transcriptVisibility: "hidden",
    };
    info.metadata = { runtimeMessage: { source }, source, visibility: "model-only" };
  }
  return {
    info,
    parts: (message.texts ?? [`<system-reminder>${source}</system-reminder>`]).map(
      (text, index) => ({
        id: `${id}-${index}`,
        sessionID: SESSION,
        messageID: id,
        type: "text",
        text,
      }),
    ),
  };
}

const user = (
  id: string,
  texts: string[],
  extra: Partial<NeutralMessage> = {},
): NeutralMessage => ({
  id,
  kind: "user",
  texts,
  ...extra,
});
const assistant = (id: string, tools: NeutralMessage["tools"] = []): NeutralMessage => ({
  id,
  kind: "assistant",
  tools,
});
const hidden = (id: string): NeutralMessage => ({ id, kind: "hidden" });
const interrupt = (id: string): NeutralMessage => ({ id, kind: "interrupt" });

function snapshotOf(messages: NeutralMessage[]): MemoryExtractionSnapshot {
  return {
    boundaryMessageId: messages.at(-1)!.id as never,
    durableMessages: messages.map(nodeMessage) as never,
    memoryRoot: MEMORY_ROOT,
    workingDirectory: WORKSPACE,
    workspaceRoot: WORKSPACE,
  };
}

const writeIn = (name: string, status: "pending" | "error" | "completed" = "completed") => ({
  tool: "Write" as const,
  file_path: `${MEMORY_ROOT}/${name}`,
  status,
});

export const eligibilityInputs: {
  name: string;
  cursor: string | null;
  messages: NeutralMessage[];
}[] = [
  {
    name: "one eligible message, no cursor",
    cursor: null,
    messages: [user("u1", ["remember to use tabs"])],
  },
  { name: "two words only", cursor: null, messages: [user("u1", ["two words"])] },
  { name: "exactly three words", cursor: null, messages: [user("u1", ["three words here"])] },
  { name: "whitespace splits words", cursor: null, messages: [user("u1", ["  a\tb\nc  "])] },
  {
    name: "short blocks are judged one by one",
    cursor: "c",
    messages: [user("c", ["previous durable request"]), user("s", ["one two", "three four"])],
  },
  {
    name: "one eligible block among short ones",
    cursor: "c",
    messages: [user("c", ["previous durable request"]), user("e", ["one two", "one two three"])],
  },
  {
    name: "synthetic and model-only text is not prose",
    cursor: "c",
    messages: [
      user("c", ["previous durable request"]),
      user("m", ["meta text has words"], { synthetic: true }),
      user("o", ["hidden text has words"], { modelOnly: true }),
    ],
  },
  {
    name: "prose only before the cursor does not count",
    cursor: "c",
    messages: [user("p", ["save this durable preference"]), user("c", ["ok"]), assistant("a")],
  },
  {
    name: "a write inside the root skips, status pending",
    cursor: "c",
    messages: [
      user("c", ["previous durable request"]),
      user("p", ["save this durable preference"]),
      assistant("w", [writeIn("pending.txt", "pending")]),
    ],
  },
  {
    name: "a write inside the root skips, status error, no extension",
    cursor: "c",
    messages: [
      user("c", ["previous durable request"]),
      user("p", ["save this durable preference"]),
      assistant("w", [
        { tool: "Edit", file_path: `${MEMORY_ROOT}/failed-without-extension`, status: "error" },
      ]),
    ],
  },
  {
    name: "a write outside the root does not skip",
    cursor: "c",
    messages: [
      user("c", ["previous durable request"]),
      user("p", ["save this durable preference"]),
      assistant("w", [
        { tool: "Write", file_path: "/workspace/not-memory.md", status: "completed" },
      ]),
    ],
  },
  {
    name: "a relative path into the root skips",
    cursor: null,
    messages: [
      user("p", ["save this durable preference"]),
      assistant("w", [
        {
          tool: "Write",
          file_path: "../storage/memories/project/memory/a.md",
          status: "completed",
        },
      ]),
    ],
  },
  {
    name: "the root itself is not contained",
    cursor: null,
    messages: [
      user("p", ["save this durable preference"]),
      assistant("w", [{ tool: "Write", file_path: MEMORY_ROOT, status: "completed" }]),
    ],
  },
  {
    name: "a write before the cursor is not scanned",
    cursor: "c",
    messages: [
      assistant("w", [writeIn("old.md")]),
      user("c", ["x"]),
      user("p", ["new durable preference here"]),
    ],
  },
  {
    name: "a missing cursor does not backscan writes but counts everything",
    cursor: "gone",
    messages: [assistant("w", [writeIn("old.md")]), user("p", ["new durable preference here"])],
  },
  {
    name: "a missing cursor and no prose",
    cursor: "gone",
    messages: [user("p", ["no"]), assistant("a")],
  },
  {
    name: "hidden records are not counted, an interrupt marker is",
    cursor: "c",
    messages: [
      user("c", ["already extracted"]),
      hidden("env"),
      user("p", ["remember the durable preference"]),
      interrupt("i"),
    ],
  },
  {
    name: "assistant messages count",
    cursor: "c",
    messages: [
      user("c", ["already extracted"]),
      user("p", ["remember the durable preference"]),
      assistant("a1"),
      assistant("a2"),
    ],
  },
  {
    name: "the cursor is the last message",
    cursor: "c",
    messages: [user("p", ["remember the durable preference"]), user("c", ["x"])],
  },
].map((item) => {
  const messages = item.messages;
  return {
    ...item,
    expected: evaluateMemoryExtraction(snapshotOf(messages), (item.cursor ?? undefined) as never),
  };
});

// ---------------------------------------------------------------- scheduler

export const sharedConversation: NeutralMessage[] = [
  user("m1", ["first durable preference here"]),
  assistant("m2"),
  user("m3", ["second durable preference here"]),
  assistant("m4"),
  user("m5", ["no"]),
  assistant("m6"),
  user("m7", ["third durable preference here"]),
  assistant("m8"),
  user("m9", ["fourth durable preference here"]),
  assistant("m10", [writeIn("fact.md")]),
];

type Op =
  | { op: "schedule"; upto: number }
  | { op: "finish"; exec: number; status: "success" | "no-op" | "error" | "aborted" }
  | { op: "shutdown" };

const schedulerScripts: { name: string; ops: Op[] }[] = [
  {
    name: "one run and success moves the cursor",
    ops: [
      { op: "schedule", upto: 2 },
      { op: "finish", exec: 0, status: "success" },
    ],
  },
  {
    name: "a no-op moves the cursor too",
    ops: [
      { op: "schedule", upto: 2 },
      { op: "finish", exec: 0, status: "no-op" },
    ],
  },
  {
    name: "pending keeps only the latest snapshot",
    ops: [
      { op: "schedule", upto: 2 },
      { op: "schedule", upto: 4 },
      { op: "schedule", upto: 9 },
      { op: "finish", exec: 0, status: "success" },
      { op: "finish", exec: 1, status: "success" },
    ],
  },
  {
    name: "error does not move the cursor and the latest still runs",
    ops: [
      { op: "schedule", upto: 2 },
      { op: "schedule", upto: 4 },
      { op: "finish", exec: 0, status: "error" },
      { op: "finish", exec: 1, status: "success" },
    ],
  },
  {
    name: "aborted does not move the cursor",
    ops: [
      { op: "schedule", upto: 2 },
      { op: "schedule", upto: 4 },
      { op: "finish", exec: 0, status: "aborted" },
      { op: "finish", exec: 1, status: "success" },
    ],
  },
  {
    name: "a skip for no prose advances the cursor without running",
    ops: [
      { op: "schedule", upto: 4 },
      { op: "finish", exec: 0, status: "success" },
      { op: "schedule", upto: 6 },
    ],
  },
  {
    name: "a skip after a run: the pending snapshot has no new prose",
    ops: [
      { op: "schedule", upto: 4 },
      { op: "schedule", upto: 6 },
      { op: "finish", exec: 0, status: "success" },
    ],
  },
  {
    name: "a direct write skips and advances",
    ops: [
      { op: "schedule", upto: 4 },
      { op: "finish", exec: 0, status: "success" },
      { op: "schedule", upto: 8 },
      { op: "schedule", upto: 10 },
      { op: "finish", exec: 1, status: "success" },
    ],
  },
  {
    name: "the message count follows the cursor",
    ops: [
      { op: "schedule", upto: 2 },
      { op: "finish", exec: 0, status: "success" },
      { op: "schedule", upto: 4 },
      { op: "finish", exec: 1, status: "success" },
      { op: "schedule", upto: 7 },
      { op: "finish", exec: 2, status: "success" },
    ],
  },
  {
    name: "a snapshot scheduled after the run ended runs at once",
    ops: [
      { op: "schedule", upto: 2 },
      { op: "finish", exec: 0, status: "success" },
      { op: "schedule", upto: 4 },
      { op: "finish", exec: 1, status: "error" },
      { op: "schedule", upto: 4 },
      { op: "finish", exec: 2, status: "success" },
    ],
  },
  {
    name: "shutdown drops pending, keeps the cursor and refuses later schedules",
    ops: [
      { op: "schedule", upto: 2 },
      { op: "schedule", upto: 4 },
      { op: "shutdown" },
      { op: "finish", exec: 0, status: "success" },
      { op: "schedule", upto: 9 },
    ],
  },
  {
    name: "shutdown before anything runs",
    ops: [{ op: "shutdown" }, { op: "schedule", upto: 2 }],
  },
];

const tick = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

async function runSchedulerScript(script: { name: string; ops: Op[] }) {
  const started: { boundary: string; messageCount: number }[] = [];
  const pendingExec: {
    resolve: (status: MemoryExtractionExecutionStatus) => void;
    reject: (e: Error) => void;
  }[] = [];
  const scheduler = createMemoryExtractionScheduler((input) => {
    started.push({
      boundary: input.snapshot.boundaryMessageId as string,
      messageCount: input.messageCount,
    });
    return new Promise<MemoryExtractionExecutionStatus>((resolve, reject) => {
      pendingExec.push({ resolve, reject });
    });
  });
  const steps: unknown[] = [];
  for (const op of script.ops) {
    if (op.op === "schedule") scheduler.schedule(snapshotOf(sharedConversation.slice(0, op.upto)));
    else if (op.op === "shutdown") scheduler.shutdown();
    else if (!pendingExec[op.exec])
      throw new Error(`script "${script.name}": execution ${op.exec} never started`);
    else if (op.status === "error") pendingExec[op.exec]!.reject(new Error("boom"));
    else pendingExec[op.exec]!.resolve(op.status === "no-op" ? "no-op" : op.status);
    await tick();
    steps.push({
      started: started.length,
      cursor: scheduler.getCursor() ?? null,
      hasPendingWork: scheduler.hasPendingWork(),
    });
  }
  return { ...script, started, steps };
}

export const schedulerCases = [];
for (const script of schedulerScripts) schedulerCases.push(await runSchedulerScript(script));
