// The memory agent tool policy matrix of the extraction goldens: Node's evaluateMemoryAgentToolPolicy.
import { evaluateMemoryAgentToolPolicy } from "../../apps/zcode-cli/packages/core/src/memory/memory-agent-loop.ts";

// ---------------------------------------------------------------- tool policy

export const catalog = [
  { name: "Read", sideEffectScope: "none" },
  { name: "Grep", sideEffectScope: "none" },
  { name: "Glob", sideEffectScope: "none" },
  { name: "Write", sideEffectScope: "workspace" },
  { name: "Edit", sideEffectScope: "workspace" },
  { name: "Bash", sideEffectScope: "workspace" },
  { name: "Agent", sideEffectScope: "session" },
  { name: "WebFetch", sideEffectScope: "network" },
  { name: "WebSearch", sideEffectScope: "network" },
  { name: "mcp__srv__tool", sideEffectScope: "none" },
  { name: "TodoWrite", sideEffectScope: "session" },
  { name: "NetworkRead", sideEffectScope: "network" },
];
export const policyRoot = "/workspace/.memory";
const policyCases: { name: string; tool: string; input: unknown }[] = [];
const add = (name: string, tool: string, input: unknown) => policyCases.push({ name, tool, input });
for (const tool of ["Read", "Grep", "Glob"])
  add(`${tool} is allowed`, tool, { file_path: "/etc/passwd", pattern: "x" });
add("an unknown tool", "NoSuchTool", {});
add("an unknown mcp tool", "mcp__other__tool", {});
add("Agent", "Agent", { prompt: "x" });
add("an mcp tool in the catalog", "mcp__srv__tool", {});
add("WebFetch", "WebFetch", { url: "https://example.com" });
add("a network tool", "NetworkRead", {});
add("a session tool", "TodoWrite", { todos: [] });
for (const file of [
  `${policyRoot}/a.md`,
  `${policyRoot}/nested/a.md`,
  `${policyRoot}/a.MD`,
  `${policyRoot}/a.txt`,
  `${policyRoot}/.md`,
  `${policyRoot}`,
  `${policyRoot}/`,
  `${policyRoot}/../outside.md`,
  `${policyRoot}/nested/../a.md`,
  `${policyRoot}//double//a.md`,
  "/workspace/other.md",
  "/workspace/.memory-sibling/a.md",
  `${policyRoot}/.git/a.md`,
  `${policyRoot}/hooks/a.md`,
  `${policyRoot}/Skills/a.md`,
  `${policyRoot}/config/a.md`,
  `${policyRoot}/.fork_dream-journal/a.md`,
  `${policyRoot}/.FORK_DREAM-JOURNAL/a.md`,
  `${policyRoot}/.zcode/a.md`,
  `${policyRoot}/node_modules/a.md`,
  `${policyRoot}/ok.md:stream`,
  `${policyRoot}/dir./a.md`,
  `${policyRoot}/​hooks/a.md`,
  "a.md",
  "../a.md",
  ".memory/a.md",
  "~/.memory/a.md",
  "",
]) {
  for (const tool of ["Write", "Edit"])
    add(`${tool} ${JSON.stringify(file)}`, tool, { file_path: file });
}
add("Write without a path", "Write", {});
add("Write with a non-string path", "Write", { file_path: 4 });
add("Write with a null input", "Write", null);
const bashCommands = [
  "ls",
  "ls /workspace/.memory",
  "cat /etc/hosts",
  "grep -rn foo /workspace",
  "find /workspace -name '*.md'",
  "wc -l a.md",
  "head -n 5 a.md",
  "tail -f a.md",
  "stat a.md",
  "pwd",
  "echo hi",
  "echo hi > out.txt",
  "ls && rm a.md",
  "ls; ls",
  "ls | head",
  "git status",
  "git log --oneline",
  "git commit -m x",
  "git -C /x status",
  "sed -i s/a/b/ a.md",
  "find . -delete",
  "find . -exec rm {} +",
  "cat $(whoami)",
  "FOO=1 ls",
  "ls `pwd`",
  "python x.py",
  "curl https://example.com",
  "rm /workspace/.memory/a.md",
  "rm /workspace/.memory/nested/a.md",
  "rm -f /workspace/.memory/a.md",
  "rm -- /workspace/.memory/a.md",
  "rm -rf /workspace/.memory/a.md",
  "rm -r /workspace/.memory/a.md",
  "rm -fr /workspace/.memory/a.md",
  "rm -R /workspace/.memory/a.md",
  "rm --recursive /workspace/.memory/a.md",
  "rm /workspace/.memory/a.md /workspace/.memory/b.md",
  "rm /workspace/.memory/*.md",
  "rm /workspace/.memory/a?.md",
  "rm /workspace/.memory/[ab].md",
  "rm /workspace/.memory/a.txt",
  "rm a.md",
  "rm /workspace/other.md",
  "rm /workspace/.memory/../other.md",
  "rm /workspace/.memory",
  "rm",
  "rm -f",
  "rm /workspace/.memory/a.md > /tmp/x",
  "FOO=1 rm /workspace/.memory/a.md",
  "rm /workspace/.memory/a.md; ls",
  "rm /workspace/.memory/a.md && rm /workspace/.memory/b.md",
  "rm /workspace/.memory/.fork_dream-journal/run.md",
  "rm /workspace/.memory/.FORK_DREAM-JOURNAL/run.md",
  "rm /workspace/.memory/.git/a.md",
  "rm /workspace/.memory/hooks/a.md",
  "rm $HOME/a.md",
  "rm `echo /workspace/.memory/a.md`",
  'rm "/workspace/.memory/a b.md"',
  "rm '/workspace/.memory/a b.md'",
  "rm -i /workspace/.memory/a.md",
  "rm -v /workspace/.memory/a.md",
  "rm -d /workspace/.memory/a.md",
  "sudo rm /workspace/.memory/a.md",
  "",
  "   ",
];
for (const command of bashCommands) add(`Bash ${JSON.stringify(command)}`, "Bash", { command });
add("Bash without a command", "Bash", {});
add("Bash with a non-string command", "Bash", { command: 3 });

export const policyResults = policyCases.map((item) => ({
  ...item,
  expected: evaluateMemoryAgentToolPolicy({
    bashShellSelection: undefined,
    rootDir: policyRoot,
    toolCall: { id: "call", name: item.tool, input: item.input as never },
    tools: catalog.map((tool) => ({
      ...tool,
      inputSchema: { type: "object" },
      readOnly: false,
    })) as never,
    workingDirectory: "/workspace",
    workspaceRoot: "/workspace",
  }),
}));
