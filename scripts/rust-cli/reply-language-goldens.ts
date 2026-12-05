#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the reply language goldens (specs/fork-rust-reply-language.md).
 *
 * Drives Node's own code, no copy of it:
 * - `buildRuntimeContextAnnouncements` (core `runtime/methods/context-refresh.ts`) over scenarios of Host reads
 *   (unset, set, changed, same value again, back to unset, a failed read) and feeds what it emits back into the history,
 *   as `persistAnnouncements` does;
 * - `restateContextAfterCompact` for the compaction cases;
 * - `latestAnnouncedLanguage` and `languageOfReminderBody` for the title rule;
 * - `buildLanguageReminderBody` for the escaping;
 * - `zcodeSessionReadReplyLanguageResultSchema` for what a Host reply may hold.
 * It writes packages/rust-cli/crates/context/tests/golden/reply-language.json. Rust replays every scenario
 * (crates/context/src/language_golden_tests.rs, crates/protocol-zcode/src/reply_language_tests.rs).
 *
 * Run from the repository root. Importing Node's core pulls in the built packages it depends on, so a fresh checkout
 * builds them once first (the output is git-ignored):
 *   pnpm --filter "@zcode/core^..." build
 *   TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.nested-goldens.json \
 *     pnpm exec tsx scripts/rust-cli/reply-language-goldens.ts
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  systemReminderAttachmentEntry,
  type RuntimeAttachmentEntry,
  type RuntimeMessageEntry,
} from "../../apps/zcode-cli/packages/core/src/agent/message-history.ts";
import {
  buildRuntimeContextAnnouncements,
  latestAnnouncedLanguage,
  restateContextAfterCompact,
} from "../../apps/zcode-cli/packages/core/src/runtime/methods/context-refresh.ts";
import {
  buildLanguageReminderBody,
  languageOfReminderBody,
  LANGUAGE_CLEARED_REMINDER,
} from "../../apps/zcode-cli/packages/core/src/runtime/helpers/runtime-reminders.ts";
import { zcodeSessionReadReplyLanguageResultSchema } from "../../packages/shared/src/zcode-protocol/index.ts";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "../..");
const golden = join(root, "packages/rust-cli/crates/context/tests/golden");
mkdirSync(golden, { recursive: true });

type Read = { set: string } | "unset" | "failed";
type Step = { read: Read } | { compact: { keptLanguage: string | null } };
interface Flow {
  name: string;
  taskType: string;
  contextResult?: "none" | "no_env_info";
  steps: Step[];
}

const language = (body: string): RuntimeAttachmentEntry =>
  systemReminderAttachmentEntry("language", body);
const languageContents = (entries: readonly RuntimeMessageEntry[]): string[] =>
  entries.flatMap((entry) =>
    entry.kind === "attachment" && entry.metadata.source === "language" ? [entry.content] : [],
  );

const runtimeOf = (taskType: string) => ({ config: { taskType } }) as never;

const flows: Flow[] = [
  { name: "unset from the start, twice", taskType: "interactive", steps: [r("unset"), r("unset")] },
  {
    name: "set, then the same value again",
    taskType: "interactive",
    steps: [r({ set: "简体中文" }), r({ set: "简体中文" }), r({ set: "简体中文" })],
  },
  {
    name: "set, changed, the same again",
    taskType: "interactive",
    steps: [r({ set: "English" }), r({ set: "日本語" }), r({ set: "日本語" })],
  },
  {
    name: "set, cleared, cleared again, set to the same value",
    taskType: "interactive",
    steps: [r({ set: "Русский" }), r("unset"), r("unset"), r({ set: "Русский" })],
  },
  {
    name: "a failed read changes nothing",
    taskType: "interactive",
    steps: [
      r("failed"),
      r({ set: "English" }),
      r("failed"),
      r({ set: "English" }),
      r("failed"),
      r("unset"),
      r("failed"),
      r("unset"),
    ],
  },
  {
    name: "a failed read first, unset next",
    taskType: "interactive",
    steps: [r("failed"), r("unset"), r({ set: "Українська" })],
  },
  {
    name: "after a compaction the latest language is restated once",
    taskType: "interactive",
    steps: [
      r({ set: "English" }),
      r({ set: "Deutsch" }),
      c(null),
      r({ set: "Deutsch" }),
      r({ set: "English" }),
    ],
  },
  {
    name: "a compaction whose kept tail has a language restates nothing",
    taskType: "interactive",
    steps: [r({ set: "English" }), c("Deutsch"), r({ set: "Deutsch" }), r("unset")],
  },
  {
    name: "a compaction after a clear restates nothing",
    taskType: "interactive",
    steps: [r({ set: "English" }), r("unset"), c(null), r("unset"), r({ set: "English" })],
  },
  {
    name: "a compaction with no language in the history restates nothing",
    taskType: "interactive",
    steps: [r("unset"), c(null), r("unset")],
  },
  {
    name: "two compactions in a row",
    taskType: "interactive",
    steps: [r({ set: "English" }), c(null), c(null), r({ set: "English" })],
  },
  {
    name: "announced without any environment section (no env_info)",
    taskType: "interactive",
    contextResult: "no_env_info",
    steps: [r({ set: "English" }), r("unset")],
  },
  {
    name: "announced with no context result at all",
    taskType: "interactive",
    contextResult: "none",
    steps: [r({ set: "English" })],
  },
  { name: "a fork is a main thread", taskType: "fork", steps: [r({ set: "English" })] },
  {
    name: "a subagent child gets none",
    taskType: "subagent_child",
    steps: [r({ set: "English" })],
  },
  {
    name: "a workflow child gets none",
    taskType: "workflow_child",
    steps: [r({ set: "English" })],
  },
  {
    name: "a nested workflow child gets none",
    taskType: "nested_workflow_child",
    steps: [r({ set: "English" })],
  },
  {
    name: "escaping before the template",
    taskType: "interactive",
    steps: [r({ set: "a & <b> \"c\" 'd'\nline\u0000\u001f\u007f\u0085   \u{1F600} é" })],
  },
];

function r(read: Read): Step {
  return { read };
}
function c(keptLanguage: string | null): Step {
  return { compact: { keptLanguage } };
}

function contextResultOf(kind: Flow["contextResult"]): never {
  if (kind === "no_env_info") return { sections: [{ source: "other" }] } as never;
  return undefined as never;
}

function runFlow(flow: Flow) {
  const runtime = runtimeOf(flow.taskType);
  let entries: RuntimeMessageEntry[] = [];
  const steps = flow.steps.map((step) => {
    if ("compact" in step) {
      const kept: RuntimeMessageEntry[] =
        step.compact.keptLanguage === null
          ? []
          : [language(buildLanguageReminderBody(step.compact.keptLanguage))];
      const restated = restateContextAfterCompact(runtime, entries, kept);
      entries = [...kept, ...restated];
      return { ...step, restated: languageContents(restated), history: languageContents(entries) };
    }
    const reply = step.read === "unset" ? null : step.read === "failed" ? undefined : step.read.set;
    const announced = buildRuntimeContextAnnouncements(runtime, entries, {
      contextResult: contextResultOf(flow.contextResult),
      environment: undefined,
      model: {} as never,
      outputStyle: undefined,
      replyLanguage: reply,
    });
    entries = [...entries, ...announced];
    return {
      ...step,
      announced: languageContents(announced),
      history: languageContents(entries),
    };
  });
  return {
    name: flow.name,
    taskType: flow.taskType,
    contextResult: flow.contextResult ?? "none",
    steps,
  };
}

// ---- Bodies: the text and its way back ---------------------------------------------------------------------------
const inputs = [
  "English",
  "简体中文",
  "Português (Brasil)",
  "a & b",
  "&lt;",
  "<b>&</b>",
  "x > y < z",
  "say \"hi\" and 'bye'",
  "line one\nline two",
  "tab\there",
  "\u0000\u001f\u007f\u0080\u009f",
  "  and  ",
  "emoji \u{1F600} and \u{1F1FA}\u{1F1E6}",
  "$& $' $` $1",
];
const bodies = inputs.map((input) => {
  const body = buildLanguageReminderBody(input);
  return { input, body, language: languageOfReminderBody(body) ?? null };
});
const tampered = [
  `${buildLanguageReminderBody("日本語")} extra`,
  buildLanguageReminderBody("日本語").replace("Always", "always"),
  "",
  LANGUAGE_CLEARED_REMINDER,
].map((body) => ({ body, language: languageOfReminderBody(body) ?? null }));

// ---- Title: the latest announcement, unless it was a clear ------------------------------------------------------
const tricky = "A & <B> $& é";
const announced = (value: string) => buildLanguageReminderBody(value);
const titleCases = [
  { name: "no history", history: [] as string[] },
  { name: "one language", history: [announced("日本語")] },
  { name: "the latest of two", history: [announced("日本語"), announced("English")] },
  { name: "cleared last", history: [announced("日本語"), LANGUAGE_CLEARED_REMINDER] },
  { name: "cleared first", history: [LANGUAGE_CLEARED_REMINDER, announced(tricky)] },
  { name: "tampered", history: [`${announced("日本語")} extra`] },
  { name: "escaped value", history: [announced(tricky)] },
].map((item) => ({
  ...item,
  latest: latestAnnouncedLanguage(item.history.map((content) => language(content))) ?? null,
}));

// ---- Host replies ---------------------------------------------------------------------------------------------------
const longAscii = (n: number) => "a".repeat(n);
const replyInputs: { name: string; reply: unknown }[] = [
  { name: "unset", reply: { language: null } },
  { name: "a language", reply: { language: "English" } },
  { name: "padded", reply: { language: "  English \n" } },
  { name: "padded with no-break space and BOM", reply: { language: " ﻿English " } },
  { name: "blank", reply: { language: "   " } },
  { name: "empty", reply: { language: "" } },
  { name: "256 characters", reply: { language: longAscii(256) } },
  { name: "257 characters", reply: { language: longAscii(257) } },
  { name: "256 characters and padding", reply: { language: ` ${longAscii(256)} ` } },
  // zod counts code points here, not UTF-16 units (the title decoder below counts UTF-16 units: a different thing).
  { name: "128 astral characters", reply: { language: "\u{1F600}".repeat(128) } },
  { name: "129 astral characters", reply: { language: "\u{1F600}".repeat(129) } },
  { name: "256 astral characters", reply: { language: "\u{1F600}".repeat(256) } },
  { name: "257 astral characters", reply: { language: "\u{1F600}".repeat(257) } },
  { name: "255 ascii and one astral", reply: { language: `${longAscii(255)}\u{1F600}` } },
  { name: "256 ascii and one astral", reply: { language: `${longAscii(256)}\u{1F600}` } },
  { name: "combining marks count each", reply: { language: "e\u0301".repeat(128) } },
  { name: "combining marks over", reply: { language: "e\u0301".repeat(129) } },
  { name: "extra key", reply: { language: "English", extra: 1 } },
  { name: "missing key", reply: {} },
  { name: "not a string", reply: { language: 5 } },
  { name: "not an object", reply: "English" },
  { name: "null result", reply: null },
].map((item) => {
  const parsed = zcodeSessionReadReplyLanguageResultSchema.safeParse(item.reply);
  return {
    ...item,
    valid: parsed.success,
    language: parsed.success ? parsed.data.language : null,
  };
});

const out = {
  cleared: LANGUAGE_CLEARED_REMINDER,
  bodies,
  tampered,
  flows: flows.map(runFlow),
  titles: titleCases,
  replies: replyInputs,
};
writeFileSync(join(golden, "reply-language.json"), `${JSON.stringify(out, null, 2)}\n`);
console.log(
  `wrote reply-language.json: ${bodies.length} bodies, ${flows.length} flows, ${titleCases.length} title cases, ${replyInputs.length} replies`,
);
