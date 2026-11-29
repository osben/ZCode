// The touched-path and session-filter sections of the dream goldens, from Node's real collector and filter.
import { collectDreamTouchedPaths } from "../../apps/zcode-cli/packages/core/src/memory/dream.ts";

export async function touchedGolden(): Promise<
  { touched: { root: string; cases: unknown[] } } & Record<string, unknown>
> {
  // ---------------------------------------------------------------- touched paths

  const ROOT = "/storage/memory";
  const touchedCases: {
    name: string;
    calls: { name: string; input: unknown }[];
    workingDirectory?: string;
  }[] = [
    { name: "Write inside", calls: [{ name: "Write", input: { file_path: `${ROOT}/a.md` } }] },
    { name: "Edit inside", calls: [{ name: "Edit", input: { file_path: `${ROOT}/sub/a.md` } }] },
    {
      name: "a non-markdown file",
      calls: [{ name: "Write", input: { file_path: `${ROOT}/a.txt` } }],
    },
    {
      name: "an uppercase extension",
      calls: [{ name: "Write", input: { file_path: `${ROOT}/a.MD` } }],
    },
    {
      name: "outside the root",
      calls: [{ name: "Write", input: { file_path: "/workspace/a.md" } }],
    },
    {
      name: "a sibling with the root as prefix",
      calls: [{ name: "Write", input: { file_path: `${ROOT}-x/a.md` } }],
    },
    {
      name: "dot dot out of the root",
      calls: [{ name: "Write", input: { file_path: `${ROOT}/../a.md` } }],
    },
    {
      name: "dot dot staying inside",
      calls: [{ name: "Write", input: { file_path: `${ROOT}/x/../a.md` } }],
    },
    {
      name: "the journal directory is not filtered",
      calls: [{ name: "Write", input: { file_path: `${ROOT}/.fork_dream-journal/a.md` } }],
    },
    {
      name: "a sensitive segment is not filtered",
      calls: [{ name: "Write", input: { file_path: `${ROOT}/.git/a.md` } }],
    },
    {
      name: "a relative path",
      calls: [{ name: "Write", input: { file_path: "a.md" } }],
      workingDirectory: ROOT,
    },
    { name: "a relative path elsewhere", calls: [{ name: "Write", input: { file_path: "a.md" } }] },
    { name: "an empty path", calls: [{ name: "Write", input: { file_path: "" } }] },
    { name: "a path that is not text", calls: [{ name: "Write", input: { file_path: 5 } }] },
    { name: "no input", calls: [{ name: "Write", input: null }] },
    {
      name: "Read is not a touch",
      calls: [{ name: "Read", input: { file_path: `${ROOT}/a.md` } }],
    },
    {
      name: "rm of two files",
      calls: [{ name: "Bash", input: { command: `rm ${ROOT}/a.md ${ROOT}/b.md` } }],
    },
    {
      name: "rm with options",
      calls: [{ name: "Bash", input: { command: `rm -f -- ${ROOT}/a.md` } }],
    },
    {
      name: "rm with a recursive option",
      calls: [{ name: "Bash", input: { command: `rm -rf ${ROOT}/a.md` } }],
    },
    {
      name: "rm of a non-markdown file",
      calls: [{ name: "Bash", input: { command: `rm ${ROOT}/a.txt ${ROOT}/b.md` } }],
    },
    {
      name: "rm of a relative path",
      calls: [{ name: "Bash", input: { command: "rm a.md" } }],
      workingDirectory: ROOT,
    },
    {
      name: "rm inside a pipeline",
      calls: [{ name: "Bash", input: { command: `ls && rm ${ROOT}/a.md; rm ${ROOT}/b.md` } }],
    },
    { name: "rm after cd", calls: [{ name: "Bash", input: { command: `cd ${ROOT} && rm a.md` } }] },
    { name: "rm with a glob", calls: [{ name: "Bash", input: { command: `rm ${ROOT}/*.md` } }] },
    {
      name: "rm with a quoted path",
      calls: [{ name: "Bash", input: { command: `rm "${ROOT}/a b.md"` } }],
    },
    {
      name: "rm through a variable",
      calls: [{ name: "Bash", input: { command: `X=1 rm ${ROOT}/a.md` } }],
    },
    { name: "sudo rm", calls: [{ name: "Bash", input: { command: `sudo rm ${ROOT}/a.md` } }] },
    {
      name: "cat is not a touch",
      calls: [{ name: "Bash", input: { command: `cat ${ROOT}/a.md` } }],
    },
    { name: "an empty command", calls: [{ name: "Bash", input: { command: "" } }] },
    { name: "a command that is not text", calls: [{ name: "Bash", input: { command: 3 } }] },
    {
      name: "first-seen order across calls",
      calls: [
        { name: "Write", input: { file_path: `${ROOT}/b.md` } },
        { name: "Bash", input: { command: `rm ${ROOT}/a.md ${ROOT}/b.md` } },
        { name: "Edit", input: { file_path: `${ROOT}/a.md` } },
      ],
    },
  ];
  const touchedResults = touchedCases.map((entry) => {
    const paths = new Set<string>();
    for (const [index, call] of entry.calls.entries()) {
      collectDreamTouchedPaths(paths, {
        rootDir: ROOT,
        toolCall: { id: `call-${index}`, name: call.name, input: call.input } as never,
        workingDirectory: entry.workingDirectory ?? "/workspace",
        workspaceRoot: "/workspace",
      });
    }
    return {
      ...entry,
      workingDirectory: entry.workingDirectory ?? "/workspace",
      touched: [...paths],
    };
  });

  // ---------------------------------------------------------------- session filter

  const dreamHelper =
    await import("../../apps/zcode-cli/packages/core/src/runtime/helpers/project-memory-dream.ts");
  const sessionRows = [
    { id: "cur", taskType: "interactive", workspaceID: undefined, directory: "/w" },
    { id: "a", taskType: "interactive", workspaceID: undefined, directory: "/w" },
    { id: "b", taskType: undefined, workspaceID: undefined, directory: "/w" },
    { id: "c", taskType: "fork", workspaceID: undefined, directory: "/w" },
    { id: "d", taskType: "selection_side_chat", workspaceID: undefined, directory: "/w" },
    { id: "e", taskType: "workflow_parent", workspaceID: undefined, directory: "/w" },
    { id: "f", taskType: "subagent_child", workspaceID: undefined, directory: "/w" },
    { id: "g", taskType: "workflow_child", workspaceID: undefined, directory: "/w" },
    { id: "h", taskType: "interactive", workspaceID: undefined, directory: "/other" },
    { id: "i", taskType: "interactive", workspaceID: undefined, directory: "/w/" },
    { id: "j", taskType: "interactive", workspaceID: undefined, directory: "/w/./x/.." },
    { id: "k", taskType: "interactive", workspaceID: "remote-1", directory: "/w" },
    { id: "l", taskType: "nested_workflow_child", workspaceID: undefined, directory: "/w" },
    { id: "m", taskType: "automation", workspaceID: undefined, directory: "/w" },
  ];
  const filterCases = [
    { name: "a local workspace", workspacePath: "/w", workspaceIdentity: undefined },
    { name: "a workspace identity", workspacePath: "/w", workspaceIdentity: "remote-1" },
    {
      name: "a blank identity falls back to the path",
      workspacePath: "/w",
      workspaceIdentity: "  ",
    },
    { name: "an identity that no row has", workspacePath: "/w", workspaceIdentity: "other" },
  ].map((entry) => ({
    ...entry,
    kept: dreamHelper
      .selectProjectDreamSessions({
        currentSessionId: "cur",
        sessions: sessionRows as never,
        workspacePath: entry.workspacePath,
        workspaceIdentity: entry.workspaceIdentity,
      })
      .map((session) => session.id),
  }));

  return {
    touched: { root: ROOT, cases: touchedResults },
    sessionRows,
    sessionFilters: filterCases,
  };
}
