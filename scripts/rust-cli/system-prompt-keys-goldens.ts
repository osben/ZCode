#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the system prompt key goldens (specs/fork-rust-system-prompt-keys.md): `cli-prefix`, `identity-intro`,
 * `harness`, `context-management`.
 *
 * Imports Node's own constants and builders (`buildCliPrefixSection`, `buildIdentitySection`,
 * `buildContextManagementSection`) and writes:
 * - packages/rust-cli/prompts/system/{cli_prefix,identity_intro,identity_intro_output_style,harness_block_reminders}.txt
 *   (never typed by hand), and rewrites security.txt and harness_block.txt from Node (they were already equal);
 * - packages/rust-cli/crates/context/tests/golden/system-prompt-keys.json (the default and one rendered result per case).
 * It fails when the lean Rust context management files no longer join to Node's default text.
 * Rust compares all of it (crates/context/src/system_keys_tests.rs).
 *
 * Run from the repository root:
 *   pnpm exec tsx scripts/rust-cli/system-prompt-keys-goldens.ts
 */
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  DEFAULT_CLI_PREFIX_PROMPT,
  DEFAULT_CONFIRMATION_PARAGRAPH,
  DEFAULT_CONTEXT_MANAGEMENT_PROMPT,
  DEFAULT_HARNESS_PROMPT,
  DEFAULT_IDENTITY_INTRO_PROMPT,
  OUTPUT_STYLE_IDENTITY_INTRO_PROMPT,
} from "../../packages/shared/src/system-prompt.ts";
import { buildCliPrefixSection } from "../../apps/zcode-cli/packages/core/src/context/sections/cli-prefix.ts";
import {
  buildHarnessBlock,
  buildIdentitySection,
  buildSecurityNotice,
} from "../../apps/zcode-cli/packages/core/src/context/sections/identity.ts";
import { buildContextManagementSection } from "../../apps/zcode-cli/packages/core/src/context/dynamic-sections.ts";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "../..");
const golden = join(root, "packages/rust-cli/crates/context/tests/golden");
const prompts = join(root, "packages/rust-cli/prompts/system");
mkdirSync(golden, { recursive: true });

const write = (name: string, text: string): void => writeFileSync(join(prompts, name), `${text}\n`);

// 1. Text files.
write("cli_prefix.txt", DEFAULT_CLI_PREFIX_PROMPT);
write("identity_intro.txt", DEFAULT_IDENTITY_INTRO_PROMPT);
write("identity_intro_output_style.txt", OUTPUT_STYLE_IDENTITY_INTRO_PROMPT);
write("security.txt", buildSecurityNotice());
write("harness_block.txt", buildHarnessBlock(undefined, true));
write("harness_block_reminders.txt", buildHarnessBlock(undefined, false));
if (buildHarnessBlock(undefined, true) !== DEFAULT_HARNESS_PROMPT) {
  throw new Error("buildHarnessBlock no longer renders the shared constant");
}

// 2. The lean Rust files that carry the default context management text must join to Node's constant.
const trimEnd = (text: string): string => text.replace(/\n$/, "");
const contextManagementJoined = [
  trimEnd(readFileSync(join(prompts, "context_management.txt"), "utf8")),
  trimEnd(readFileSync(join(prompts, "act_dont_rederive.txt"), "utf8")),
].join("\n\n");
if (contextManagementJoined !== DEFAULT_CONTEXT_MANAGEMENT_PROMPT) {
  throw new Error(
    "context_management.txt + act_dont_rederive.txt no longer equal DEFAULT_CONTEXT_MANAGEMENT_PROMPT",
  );
}

// The text of an override file as Rust reads it is already trimmed (Node loader); the builders trim again.
const overrideTexts = [
  { name: "plain", override: "Speak plainly." },
  { name: "padded with whitespace", override: "  \n\n  Speak plainly.\n\n  " },
  { name: "multi line", override: "# Mine\n\nLine one.\nLine two." },
  { name: "blank falls back", override: "   \n\t " },
  { name: "empty falls back", override: "" },
];

const cliPrefixCases = overrideTexts.map((item) => ({
  ...item,
  content: buildCliPrefixSection(item.override).content,
}));

const contextManagementCases = overrideTexts.map((item) => ({
  ...item,
  content: buildContextManagementSection(item.override).content,
}));

interface IdentityInput {
  name: string;
  outputStyle?: boolean;
  intro?: string;
  harness?: string;
  includeIntro?: boolean;
  includeHarness?: boolean;
  mcs?: boolean;
}

const identityInputs: IdentityInput[] = [
  { name: "default" },
  { name: "default without mid-conversation system turns", mcs: false },
  { name: "output style", outputStyle: true },
  { name: "output style without mid-conversation system turns", outputStyle: true, mcs: false },
  { name: "intro override", intro: "I am the intro." },
  { name: "intro override padded", intro: "  \n I am the intro.\n " },
  { name: "intro override blank falls back", intro: "  \t" },
  { name: "intro override beats the output style", outputStyle: true, intro: "I am the intro." },
  { name: "harness override", harness: "# Harness\n- Only one rule." },
  {
    name: "harness override stays verbatim without mid-conversation system turns",
    harness: "# Harness\n- The system may send updates, reminders, or modifications to rules.",
    mcs: false,
  },
  { name: "harness override padded", harness: "\n  # Mine\n- Rule.\n\n" },
  { name: "harness override blank falls back", harness: "   " },
  {
    name: "intro and harness overrides",
    intro: "I am the intro.",
    harness: "# Harness\n- Only one rule.",
  },
  { name: "identity off", includeIntro: false },
  { name: "identity off with an intro override", includeIntro: false, intro: "I am the intro." },
  { name: "identity off with an output style", includeIntro: false, outputStyle: true },
  { name: "harness off", includeHarness: false },
  {
    name: "harness off ignores a harness override",
    includeHarness: false,
    harness: "# Harness\n- Only one rule.",
  },
  { name: "harness off keeps an intro override", includeHarness: false, intro: "I am the intro." },
  { name: "identity and harness off", includeIntro: false, includeHarness: false },
  {
    name: "identity and harness off with both overrides",
    includeIntro: false,
    includeHarness: false,
    intro: "I am the intro.",
    harness: "# Harness\n- Only one rule.",
  },
];

const identityCases = identityInputs.map((input) => {
  const section = buildIdentitySection(
    input.outputStyle ? { name: "Style", prompt: "Answer in verse." } : undefined,
    { "identity-intro": input.intro, harness: input.harness },
    {
      includeIntro: input.includeIntro ?? true,
      includeHarness: input.includeHarness ?? true,
    },
    input.mcs ?? true,
  );
  return {
    name: input.name,
    outputStyle: input.outputStyle ?? false,
    intro: input.intro ?? null,
    harness: input.harness ?? null,
    includeIntro: input.includeIntro ?? true,
    includeHarness: input.includeHarness ?? true,
    mcs: input.mcs ?? true,
    content: section.content,
  };
});

const body = {
  cliPrefix: { default: buildCliPrefixSection().content, cases: cliPrefixCases },
  identity: { sectionName: "Agent Identity", cases: identityCases },
  contextManagement: {
    default: buildContextManagementSection().content,
    cases: contextManagementCases,
  },
  confirmation: DEFAULT_CONFIRMATION_PARAGRAPH,
};
writeFileSync(join(golden, "system-prompt-keys.json"), `${JSON.stringify(body, null, 2)}\n`);

console.log(
  `wrote 4 text files and ${identityCases.length} identity, ${cliPrefixCases.length} cli prefix, ${contextManagementCases.length} context management cases`,
);
