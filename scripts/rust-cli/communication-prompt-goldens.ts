#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the Communication prompt goldens (specs/fork-rust-communication-prompt.md).
 *
 * Imports Node's own constant (`DEFAULT_COMMUNICATION_PROMPT`) and builds the section with Node's
 * `buildDynamicBehaviorSection`, with and without an override. It writes:
 * - packages/rust-cli/prompts/system/communication.txt and communication_confirmation.txt (the default text and the
 *   confirm-first paragraph, never typed by hand);
 * - packages/rust-cli/crates/context/tests/golden/communication-prompt.json (the default, the confirm-first paragraph
 *   and one rendered section per override case).
 * Rust compares both (crates/context/src/communication_tests.rs), so a change of the Node text fails there until this
 * script runs again.
 *
 * Run from the repository root:
 *   pnpm exec tsx scripts/rust-cli/communication-prompt-goldens.ts
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  DEFAULT_COMMUNICATION_PROMPT,
  DEFAULT_CONFIRMATION_PARAGRAPH,
} from "../../packages/shared/src/system-prompt.ts";
import { buildDynamicBehaviorSection } from "../../apps/zcode-cli/packages/core/src/context/dynamic-sections.ts";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "../..");
const golden = join(root, "packages/rust-cli/crates/context/tests/golden");
const prompts = join(root, "packages/rust-cli/prompts/system");
mkdirSync(golden, { recursive: true });

const section = buildDynamicBehaviorSection();
if (section.content !== DEFAULT_COMMUNICATION_PROMPT) {
  throw new Error("buildDynamicBehaviorSection no longer renders the shared constant");
}
writeFileSync(join(prompts, "communication.txt"), `${DEFAULT_COMMUNICATION_PROMPT}\n`);
// The floor of an incognito session without `harness` (Node identity.ts). Rust's own `action_caution.txt` is an older wording.
writeFileSync(
  join(prompts, "communication_confirmation.txt"),
  `${DEFAULT_CONFIRMATION_PARAGRAPH}\n`,
);

// The text of an override file as Rust reads it is already trimmed (Node loader); the builder trims again.
const overrideCases = [
  { name: "plain", override: "Speak plainly." },
  { name: "padded with whitespace", override: "  \n\n  Speak plainly.\n\n  " },
  { name: "multi line", override: "# Mine\n\nLine one.\nLine two." },
  { name: "blank falls back", override: "   \n\t " },
  { name: "empty falls back", override: "" },
].map((item) => ({
  ...item,
  content: buildDynamicBehaviorSection(item.override).content,
}));

const body = {
  default: section.content,
  sectionName: section.name,
  sectionSource: section.source,
  confirmation: DEFAULT_CONFIRMATION_PARAGRAPH,
  overrides: overrideCases,
};
writeFileSync(join(golden, "communication-prompt.json"), `${JSON.stringify(body, null, 2)}\n`);

console.log(
  `wrote communication.txt (${section.content.length} chars) and ${overrideCases.length} override cases`,
);
