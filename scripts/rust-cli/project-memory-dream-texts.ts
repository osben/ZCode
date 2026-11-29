// The reply-adjacent texts of the dream goldens: notification, update, activity label and final summary, from Node's real functions.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { loadWithExports, nodeCore, prompts } from "./project-memory-dream-common.ts";

export async function textsGolden(): Promise<Record<string, unknown>> {
  // ---------------------------------------------------------------- notification and update texts

  const helper = await loadWithExports<{
    dreamCompletedDescription: (summary: string) => string;
    dreamNotificationTitle: (outcome: unknown) => string;
    dreamNotificationText: (outcome: unknown) => string;
    describeDreamToolActivity: (call: unknown) => string;
    formatProjectMemoryUpdate: (update: unknown) => string;
    memoryUpdateSummary: (paths: string[]) => string;
    finalAssistantText: (entries: unknown[]) => string | undefined;
    DREAM_BACKGROUND_TASK_DESCRIPTION: string;
  }>("runtime/helpers/project-memory-dream.ts", [
    "dreamCompletedDescription",
    "dreamNotificationTitle",
    "dreamNotificationText",
    "describeDreamToolActivity",
    "formatProjectMemoryUpdate",
    "memoryUpdateSummary",
    "finalAssistantText",
    "DREAM_BACKGROUND_TASK_DESCRIPTION",
  ]);
  const summaries = [
    "",
    "one line",
    "first\nsecond",
    "x".repeat(130),
    "\nstarts empty",
    `${"y".repeat(119)}éz`,
    "😀".repeat(10),
    "é".repeat(130),
  ];
  type RawError =
    | { kind: "error"; message: string }
    | { kind: "string"; value: string }
    | { kind: "none" };
  const failed = (error: RawError) => ({ status: "failed" as const, error });
  const consolidated = (summary: string, touchedPaths: string[]) => ({
    status: "consolidated" as const,
    summary,
    touchedPaths,
  });
  // The raw error marker becomes a real Error, a string or nothing, so Node's `instanceof Error` branch is the real one.
  const actualOutcome = (outcome: ReturnType<typeof failed> | ReturnType<typeof consolidated>) => {
    if (outcome.status !== "failed") return outcome;
    const error = outcome.error;
    return {
      status: "failed",
      error:
        error.kind === "error"
          ? new Error(error.message)
          : error.kind === "string"
            ? error.value
            : undefined,
    };
  };
  const notificationCases = [
    ...summaries.flatMap((summary) => [
      {
        name: `consolidated, summary ${JSON.stringify(summary).slice(0, 24)}, no files`,
        outcome: consolidated(summary, []),
      },
      {
        name: `consolidated, summary ${JSON.stringify(summary).slice(0, 24)}, two files`,
        outcome: consolidated(summary, ["/m/a.md", "/m/b.md"]),
      },
    ]),
    { name: "failed with an Error", outcome: failed({ kind: "error", message: "boom" }) },
    { name: "failed with a string", outcome: failed({ kind: "string", value: "plain" }) },
    { name: "failed with nothing", outcome: failed({ kind: "none" }) },
    { name: "failed with an empty message", outcome: failed({ kind: "error", message: "" }) },
  ].map((entry) => {
    const actual = actualOutcome(entry.outcome);
    return {
      name: entry.name,
      outcome: entry.outcome,
      description:
        entry.outcome.status === "consolidated"
          ? helper.module.dreamCompletedDescription(entry.outcome.summary)
          : null,
      title: helper.module.dreamNotificationTitle(actual),
      text: helper.module.dreamNotificationText(actual),
    };
  });

  const updateCases = [
    { paths: [] as string[], inContextPaths: [] as string[] },
    { paths: ["/m/a.md"], inContextPaths: [] as string[] },
    { paths: ["/m/a.md", "/m/MEMORY.md"], inContextPaths: ["/m/MEMORY.md"] },
    { paths: ["/m/a.md", "/m/b.md", "/m/MEMORY.md"], inContextPaths: ["/m/a.md", "/m/MEMORY.md"] },
  ].map((entry) => {
    const summary = helper.module.memoryUpdateSummary(entry.paths);
    return {
      ...entry,
      summary,
      text: helper.module.formatProjectMemoryUpdate({ ...entry, source: "dream", summary }),
    };
  });

  // The update text is cut into the lines that are fixed (written as files) and the ones that carry paths.
  const sample = helper.module
    .formatProjectMemoryUpdate({
      paths: ["/P"],
      inContextPaths: ["/P"],
      source: "dream",
      summary: "S",
    })
    .split("\n");
  if (sample.length !== 4) throw new Error("the update text changed shape");
  writeFileSync(
    join(prompts, "project_memory_update_stale.txt"),
    `${sample[2]!.split("/P").join("{{paths}}")}\n`,
  );
  writeFileSync(join(prompts, "project_memory_update_ambient.txt"), `${sample[3]}\n`);
  // "Model request N" is built inline in Node's run function; the suffix is read from the source.
  const requestSuffix = /`Model request \$\{index \+ 1\}([^`]*)`/u.exec(
    readFileSync(join(nodeCore, "runtime/helpers/project-memory-dream.ts"), "utf8"),
  )?.[1];
  if (requestSuffix === undefined) throw new Error("the request label was not found");

  const activityCases = [
    { name: "Read", input: { file_path: "/m/a.md" } },
    { name: "Write", input: { file_path: "/m/a.md", content: "x" } },
    { name: "Bash", input: { command: "ls /m" } },
    { name: "Grep", input: { pattern: "needle", path: "/t" } },
    { name: "Glob", input: { pattern: "*.md" } },
    { name: "Read", input: { file_path: "" } },
    { name: "Read", input: {} },
    { name: "Read", input: null },
    { name: "Read", input: [] },
    { name: "Bash", input: { command: "x".repeat(200) } },
    { name: "Bash", input: { command: "é".repeat(130) } },
    { name: "Bash", input: { command: `${"😀".repeat(10)}${"x".repeat(200)}` } },
    { name: "Tool", input: { query: "q", path: "p" } },
    { name: "Tool", input: { file_path: 5, command: "c" } },
  ].map((entry) => ({ ...entry, label: helper.module.describeDreamToolActivity(entry) }));

  const assistant = (blocks: unknown) => ({
    kind: "message",
    message: { role: "assistant", content: blocks },
  });
  const finalCases = [
    { name: "no entries", entries: [] as unknown[] },
    { name: "one assistant string", entries: [assistant("done")] },
    {
      name: "the last non-empty one wins",
      entries: [assistant("first"), assistant("  "), assistant("")],
    },
    {
      name: "text blocks are joined and trimmed",
      entries: [
        assistant([
          { type: "text", text: " a " },
          { type: "tool_use", id: "t", name: "Read", input: {} },
          { type: "text", text: "b\n" },
        ]),
      ],
    },
    {
      name: "tool use only",
      entries: [assistant([{ type: "tool_use", id: "t", name: "Read", input: {} }])],
    },
    {
      name: "attachments and users are skipped",
      entries: [
        assistant("kept"),
        { kind: "attachment" },
        { kind: "message", message: { role: "user", content: "no" } },
      ],
    },
  ].map((entry) => ({ ...entry, result: helper.module.finalAssistantText(entry.entries) ?? null }));
  helper.cleanup();

  return {
    constants: { taskDescription: helper.module.DREAM_BACKGROUND_TASK_DESCRIPTION, requestSuffix },
    notifications: notificationCases,
    updates: updateCases,
    activities: activityCases,
    finalTexts: finalCases,
  };
}
