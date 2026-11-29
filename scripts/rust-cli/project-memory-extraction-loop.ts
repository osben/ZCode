// The memory agent loop of the extraction goldens: Node's runMemoryAgentLoop with a fake model, rendered by Main's renderer.
import { runMemoryAgentLoop } from "../../apps/zcode-cli/packages/core/src/memory/memory-agent-loop.ts";
import { prepareRuntimeProviderRequest } from "../../apps/zcode-cli/packages/core/src/runtime/helpers/runtime-provider-request-messages.ts";
import { MEMORY_ROOT, WORKSPACE } from "./project-memory-extraction-common.ts";

// ---------------------------------------------------------------- the loop and its request

const MODEL_SELECTION = { providerId: "test", modelId: "memory-agent" };
function fakeModel(
  handler: (request: unknown) => Promise<unknown>,
  max = 32_000,
  levels = ["low", "high"],
) {
  return {
    ...MODEL_SELECTION,
    properties: {
      requiresMfjsToolSchema: false,
      contextWindow: 200_000,
      inputFormat: {
        supportsText: true,
        supportsImage: true,
        supportsVideo: true,
        supportsAudio: false,
        supportsPdf: true,
      },
      outputFormat: { supportsText: true },
      supportsToolCall: true,
      supportsJsonSchemaOutput: true,
      supportsNativeWebSearch: false,
      supportsMidConversationSystem: true,
    },
    optionSpecs: { reasoningLevel: { values: levels }, maxOutputTokens: { max } },
    options: { maxOutputTokens: max, reasoningLevel: levels.at(-1) },
    bind() {
      return this;
    },
    generateText: handler,
    streamText() {
      throw new Error("memory agent loop must not stream");
    },
  } as never;
}

const mainTools = [
  { name: "Read", inputSchema: { type: "object" }, readOnly: true, sideEffectScope: "none" },
  { name: "Write", inputSchema: { type: "object" }, readOnly: false, sideEffectScope: "workspace" },
  { name: "Edit", inputSchema: { type: "object" }, readOnly: false, sideEffectScope: "workspace" },
  { name: "Agent", inputSchema: { type: "object" }, readOnly: false, sideEffectScope: "session" },
];
const toolSearchTool = {
  name: "ToolSearch",
  inputSchema: { type: "object" },
  readOnly: true,
  sideEffectScope: "none",
};
export const requestShapes = [];
for (const [max, levels] of [
  [32_000, ["low", "high"]],
  [4_000, ["minimal", "low", "high"]],
] as const) {
  const captured: {
    messages: { role: string; content: unknown; toolCallId?: string }[];
    options: unknown;
  }[] = [];
  const answers = [
    {
      toolCalls: [
        { id: "t1", name: "Read", input: { file_path: `${MEMORY_ROOT}/MEMORY.md` } },
        { id: "t2", name: "Agent", input: {} },
      ],
    },
    { toolCalls: [{ id: "t3", name: "Edit", input: { file_path: `${MEMORY_ROOT}/MEMORY.md` } }] },
    { text: "Nothing to save.", toolCalls: [] },
  ];
  const model = fakeModel(
    async (request) => {
      const asked = request as {
        messages: { role: string; content: unknown; toolCallId?: string }[];
        options: unknown;
      };
      captured.push({ messages: asked.messages, options: asked.options });
      const answer = answers[captured.length - 1]!;
      return {
        finishReason: answer.toolCalls.length ? "tool_calls" : "stop",
        model: MODEL_SELECTION,
        text: answer.text ?? "",
        toolCalls: answer.toolCalls,
        usage: {},
      };
    },
    max,
    [...levels],
  );
  const entries = [
    { message: { role: "system", content: "SYSTEM TEXT" } },
    { message: { role: "user", content: "remember that deploys need approval" } },
    {
      message: {
        role: "assistant",
        content: "ok",
        toolCalls: [{ id: "m1", name: "Write", input: { file_path: "/x" } }],
      },
    },
    {
      message: {
        role: "tool",
        content: "done",
        toolCallId: "m1",
        toolName: "Write",
        isError: false,
      },
    },
    { message: { role: "assistant", content: "saved" } },
    { message: { role: "user", content: "EXTRACTION PROMPT" } },
  ];
  const tools = [...mainTools, toolSearchTool].filter((tool) => tool.name !== "ToolSearch");
  const executed: string[][] = [];
  await runMemoryAgentLoop({
    abortSignal: new AbortController().signal,
    bashShellSelection: undefined,
    entries: entries as never,
    executeToolCalls: async (calls) => {
      executed.push(calls.map((call) => call.name));
      const now = new Date();
      return calls.map((call) => ({
        completedAt: now,
        durationMs: 0,
        output: `ran ${call.name}`,
        startedAt: now,
        success: true,
        toolCallId: call.id,
        toolName: call.name,
      })) as never;
    },
    maxTurns: 5,
    registry: { get: () => undefined } as never,
    renderRequest: (all) => {
      const prepared = prepareRuntimeProviderRequest(
        { config: { midConversationSystem: undefined } as never },
        { applyCacheControl: true, entries: all, model, tools: tools as never },
      );
      return prepared.request as never;
    },
    model,
    rootDir: MEMORY_ROOT,
    workingDirectory: WORKSPACE,
    workspaceRoot: WORKSPACE,
  });
  requestShapes.push({
    maxOutputTokensLimit: max,
    reasoningLevels: levels,
    generateTextCalls: captured.length,
    executed,
    requests: captured.map((request) => ({
      roles: request.messages.map((message) => message.role),
      lastRole: request.messages.at(-1)!.role,
      last: request.messages.at(-1)!.content,
      toolMessages: request.messages
        .filter((message) => message.role === "tool")
        .map((message) => ({
          id: message.toolCallId,
          content: message.content,
          isError: (message as never as { isError: boolean }).isError,
        })),
      options: request.options,
    })),
    tools: tools.map((tool) => tool.name),
  });
}
