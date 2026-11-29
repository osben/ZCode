/**
 * The named stamp cases of the project memory write boundary goldens (see project-memory-write-goldens.ts): Node's real
 * `stampMemoryOriginSessionId` (the `yaml` package) over files that probe one rule each.
 */
import { stampMemoryOriginSessionId } from "../../apps/zcode-cli/packages/core/src/memory/origin-session.ts";
import { ch } from "./project-memory-write-permission.ts";

export const STAMP_ROOT = "/storage/memories/projects/project-0123456789abcdef/memory";
export const SESSION = "sess_0198aa11-bb22-7cc3-8d44-eeff00112233";

export interface StampCase {
  name: string;
  /** `model`: a shape models write, byte equality required. `exotic`: Rust may leave the file unstamped. */
  shape: "model" | "exotic";
  content: string;
  filePath: string;
  root: string;
  sessionId: string;
  expected: string;
  loneSurrogate?: true;
}

export function stamp(
  name: string,
  shape: "model" | "exotic",
  content: string,
  extra: { filePath?: string; root?: string; sessionId?: string } = {},
): StampCase {
  const filePath = extra.filePath ?? `${STAMP_ROOT}/fact.md`;
  const root = extra.root ?? STAMP_ROOT;
  const sessionId = extra.sessionId ?? SESSION;
  const expected = stampMemoryOriginSessionId({ content, filePath, memoryRoot: root, sessionId });
  // Node can cut a long run of characters outside the BMP inside a pair and write a lone surrogate, which no Rust string and
  // no JSON golden can hold: the case then has no expected text and Rust must leave the file untouched.
  const loneSurrogate = !expected.isWellFormed();
  return {
    name,
    shape,
    content,
    filePath,
    root,
    sessionId,
    expected: loneSurrogate ? "" : expected,
    ...(loneSurrogate ? { loneSurrogate: true } : {}),
  };
}

const lf = (...lines: string[]) => lines.join("\n");
const crlf = (...lines: string[]) => lines.join("\r\n");
const long =
  "Keep the build output quiet unless a step fails, and say which step it was when it does so the log stays short";
const longRu =
  "Всегда отвечать по-русски простыми словами, короткими предложениями и без лишних пояснений в конце";
const user = ["metadata:", "  type: user"];
const base = (...extra: string[]) => lf("---", "name: a", ...extra, "---", "body");
const plain = (description: string, ...meta: string[]) =>
  lf(
    "---",
    "name: a",
    `description: ${description}`,
    "metadata:",
    ...(meta.length ? meta : ["  type: user"]),
    "---",
    "body",
  );

export const named: StampCase[] = [
  stamp(
    "standard fact",
    "model",
    lf(
      "---",
      "name: feedback-agent-sdk-naming",
      'description: "Keep internal naming local"',
      "metadata:",
      "  type: feedback",
      "---",
      "",
      "Use local semantic names for internal code.",
    ),
  ),
  stamp(
    "plain description",
    "model",
    lf(
      "---",
      "name: user-role",
      "description: The user is a data scientist focused on logging",
      "metadata:",
      "  type: user",
      "---",
      "",
      "Body.",
      "",
    ),
  ),
  stamp(
    "long plain description folds",
    "model",
    lf(
      "---",
      "name: quiet-build",
      `description: ${long}`,
      "metadata:",
      "  type: feedback",
      "---",
      "",
      "Body.",
      "",
    ),
  ),
  stamp(
    "long cyrillic description folds",
    "model",
    lf(
      "---",
      "name: reply-language",
      `description: ${longRu}`,
      "metadata:",
      "  type: feedback",
      "---",
      "",
      "Body.",
      "",
    ),
  ),
  stamp(
    "long double quoted description folds",
    "model",
    lf(
      "---",
      "name: quiet-build",
      `description: "${long}"`,
      "metadata:",
      "  type: feedback",
      "---",
      "",
      "Body.",
    ),
  ),
  stamp(
    "long single quoted description folds",
    "model",
    lf(
      "---",
      "name: quiet-build",
      `description: '${long}'`,
      "metadata:",
      "  type: feedback",
      "---",
      "",
      "Body.",
    ),
  ),
  stamp(
    "single quote with an escaped quote",
    "model",
    lf(
      "---",
      "name: a",
      "description: 'it''s the rule'",
      "metadata:",
      "  type: project",
      "---",
      "x",
    ),
  ),
  stamp(
    "double quote with escaped quotes",
    "model",
    lf(
      "---",
      "name: a",
      'description: "say \\"hi\\" twice"',
      "metadata:",
      "  type: project",
      "---",
      "x",
    ),
  ),
  stamp(
    "crlf front matter",
    "model",
    crlf(
      "---",
      "name: a",
      "description: Something",
      "metadata:",
      "  type: project",
      "---",
      "",
      "Body.",
    ),
  ),
  stamp(
    "crlf long description",
    "model",
    crlf(
      "---",
      "name: a",
      `description: ${long}`,
      "metadata:",
      "  type: project",
      "---",
      "",
      "Body.",
    ),
  ),
  stamp(
    "lf opening with crlf lines",
    "exotic",
    "---\nname: a\r\ndescription: x\r\nmetadata:\r\n  type: user\r\n---\r\nbody\r\n",
  ),
  stamp(
    "crlf opening with lf lines",
    "exotic",
    "---\r\nname: a\ndescription: x\nmetadata:\n  type: user\n---\nbody\n",
  ),
  stamp("byte order mark", "exotic", `${ch(0xfeff)}${plain("x")}`),
  stamp("four space indent is normalized", "model", plain("x", "    type: user")),
  stamp(
    "origin already present",
    "model",
    lf(
      "---",
      "name: existing-memory",
      "description: Existing memory",
      "metadata:",
      "  node_type: other",
      "  type: project",
      "  originSessionId: sess_original",
      "---",
      "",
      "Updated fact.",
    ),
    { sessionId: "sess_later" },
  ),
  stamp(
    "origin present and other formatting untouched",
    "model",
    lf(
      "---",
      "name: a",
      "description:   spaced   out",
      "metadata:",
      "    type: user",
      "    originSessionId: sess_x",
      "---",
      "body",
    ),
  ),
  stamp("origin empty single quoted", "model", plain("x", "  type: user", "  originSessionId: ''")),
  stamp("origin empty double quoted", "model", plain("x", "  type: user", '  originSessionId: ""')),
  stamp("origin empty plain", "model", plain("x", "  type: user", "  originSessionId:")),
  stamp("origin null", "exotic", plain("x", "  type: user", "  originSessionId: null")),
  stamp("origin number", "exotic", plain("x", "  type: user", "  originSessionId: 123")),
  stamp("origin before type", "model", plain("x", "  originSessionId: ''", "  type: user")),
  stamp("node type already present", "model", plain("x", "  type: user", "  node_type: memory")),
  stamp("no metadata key", "model", lf("---", "name: a", "description: x", "---", "body")),
  stamp("empty metadata", "model", base("metadata:")),
  stamp("metadata is a scalar", "model", base("metadata: text")),
  stamp("metadata is a list", "exotic", base("metadata:", "  - x")),
  stamp("metadata is a flow map", "exotic", base("metadata: {type: user}")),
  stamp("no front matter", "model", "Just a note.\n"),
  stamp(
    "front matter not closed",
    "model",
    lf("---", "name: a", "metadata:", "  type: user", "body"),
  ),
  stamp("empty front matter", "model", lf("---", "---", "body")),
  stamp("blank front matter", "exotic", lf("---", "", "---", "body")),
  stamp("two blank lines front matter", "exotic", lf("---", "", "", "---", "body")),
  stamp("spaces only front matter", "exotic", lf("---", "  ", "---", "body")),
  stamp("crlf blank front matter", "exotic", crlf("---", "", "---", "body")),
  stamp("blank line before the closing fence", "exotic", base(...user, "")),
  stamp("blank line between keys", "exotic", lf("---", "name: a", "", ...user, "---", "body")),
  stamp("comment only front matter", "exotic", lf("---", "# note", "---", "body")),
  stamp("broken yaml", "model", plain("Rule: do x")),
  stamp("broken yaml unclosed quote", "model", plain('"x')),
  stamp("duplicate keys", "model", lf("---", "name: a", "name: b", ...user, "---", "body")),
  stamp("duplicate metadata keys", "model", base("metadata:", "  type: user", "  type: project")),
  stamp("tab indent", "exotic", base("metadata:", "\ttype: user")),
  stamp(
    "comments are kept",
    "exotic",
    lf(
      "---",
      "name: a # c",
      "description: x",
      "metadata:",
      "  # note",
      "  type: user",
      "---",
      "body",
    ),
  ),
  stamp("flow sequence value", "exotic", base("tags: [x, y]", ...user)),
  stamp("block sequence value", "exotic", base("tags:", "  - x", "  - y", ...user)),
  stamp(
    "folded block scalar",
    "exotic",
    lf("---", "name: a", "description: >", "  one", "  two", ...user, "---", "body"),
  ),
  stamp(
    "anchor and alias",
    "exotic",
    lf("---", "name: &n a", "description: *n", ...user, "---", "body"),
  ),
  stamp("wiki link in a plain value", "model", plain("See [[other-fact]] for context")),
  stamp("hash without a space", "model", plain("C# and F# notes")),
  stamp("colon without a space", "model", plain("Use a:b pairs")),
  stamp("boolean and number values", "model", base("draft: true", "count: 3", ...user)),
  stamp(
    "empty top level value",
    "model",
    lf("---", "name: a", "description:", ...user, "---", "body"),
  ),
  stamp("extra metadata keys", "model", plain("x", "  type: user", "  created: 2026-11-28")),
  stamp("metadata first", "model", lf("---", ...user, "name: a", "description: x", "---", "body")),
  stamp(
    "closing marker with trailing text",
    "model",
    lf("---", "name: a", ...user, "--- x", "body"),
  ),
  stamp(
    "body with a rule",
    "model",
    lf("---", "name: a", "description: x", ...user, "---", "", "Intro", "", "---", "", "More"),
  ),
  stamp("four dashes", "model", lf("----", "name: a", ...user, "---", "body")),
  stamp("opening with a trailing space", "model", lf("--- ", "name: a", ...user, "---", "body")),
  stamp(
    "closing at the end of the file",
    "model",
    lf("---", "name: a", "description: x", ...user, "---"),
  ),
  stamp("upper case extension is not stamped", "model", base(...user), {
    filePath: `${STAMP_ROOT}/fact.MD`,
  }),
  stamp("outside the root", "model", base(...user), { filePath: "/workspace/fact.md" }),
  stamp("the root itself", "model", base(...user), { filePath: STAMP_ROOT }),
  stamp("not markdown", "model", base(...user), { filePath: `${STAMP_ROOT}/fact.txt` }),
  stamp("nested file", "model", base(...user), { filePath: `${STAMP_ROOT}/sub/dir/fact.md` }),
  stamp("sensitive segment is still stamped", "model", base(...user), {
    filePath: `${STAMP_ROOT}/skills/fact.md`,
  }),
  stamp("index file", "model", "- [Fact](fact.md) - hook\n"),
  stamp("child agent root", "model", plain(long), {
    filePath: "/storage/agent-memory/reviewer/pref.md",
    root: "/storage/agent-memory/reviewer",
  }),
  stamp("project agent root", "model", base(...user), {
    filePath: "/workspace/.zcode/agent-memory/reviewer/pref.md",
    root: "/workspace/.zcode/agent-memory/reviewer",
  }),
  stamp("numeric looking session id", "model", base(...user), { sessionId: "1234567890" }),
  stamp("session id that looks like a boolean", "model", base(...user), { sessionId: "true" }),
  stamp("session id with a colon and space", "exotic", base(...user), { sessionId: "a: b" }),
  stamp("empty session id", "exotic", base(...user), { sessionId: "" }),
  stamp("very long key", "exotic", lf("---", `${"k".repeat(70)}: v`, ...user, "---", "body")),
  stamp("emoji description", "model", plain("😀 note ".repeat(14).trim())),
  stamp("cjk description", "model", plain("记住这个规则".repeat(14))),
  stamp(
    "description exactly at the fold edge",
    "model",
    plain(`${"w".repeat(30)} ${"x".repeat(37)}`),
  ),
  stamp(
    "description one past the fold edge",
    "model",
    plain(`${"w".repeat(30)} ${"x".repeat(38)}`),
  ),
  stamp("one long word", "model", plain("x".repeat(200))),
  stamp(
    "long words and spaces",
    "model",
    plain(`${"y".repeat(60)} ${"z".repeat(60)} ${"q".repeat(60)}`),
  ),
  stamp("plain value that needs quotes after parsing", "exotic", plain("- x")),
  stamp("double quoted emoji run is cut inside a pair", "exotic", plain(`"${"😀".repeat(80)}"`)),
  stamp("single quoted emoji run has no space to cut at", "exotic", plain(`'${"😀".repeat(80)}'`)),
];
