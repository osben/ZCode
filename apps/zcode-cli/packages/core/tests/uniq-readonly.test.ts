import { describe, expect, it } from "vitest";
import { isRuntimeReadOnlyBashCommand } from "../src/tool/handlers/bash-semantics.js";

// Shared with packages/rust-cli/crates/policy/src/shell/readonly_tests.rs (specs/readonly-uniq-output-file.md).
const READ_ONLY = [
  "uniq file",
  "uniq -c file",
  "sort x | uniq -c",
  "uniq -f 2 file",
  "uniq -s 1 -w 3 file",
  "uniq --skip-fields=2 file",
  "uniq --count --ignore-case file",
  "uniq --all-repeated=prepend file",
  "uniq -D file",
  "uniq -- file",
  "uniq",
  "uniq -",
  "uniq --version",
  "uniq '*.txt'",
];

const NOT_READ_ONLY = [
  "uniq in out",
  "uniq -c in out",
  "uniq -- in out",
  "uniq file -c",
  "uniq --output=x file",
  "uniq -o x file",
  "uniq -f x file",
  "uniq -f",
  "uniq *.txt",
  "uniq a?",
  "uniq in > out",
];

describe("uniq read-only policy", () => {
  it.each(READ_ONLY)("treats %s as read-only", (command) => {
    expect(isRuntimeReadOnlyBashCommand(command)).toBe(true);
  });
  it.each(NOT_READ_ONLY)("does not treat %s as read-only", (command) => {
    expect(isRuntimeReadOnlyBashCommand(command)).toBe(false);
  });
});
