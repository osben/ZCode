# Node CLI: lone surrogate sanitizing and unreadable skill entries (upstream 4.1.2)

Two small Node CLI fixes taken from the upstream 4.1.2 release notes. Upstream shipped no source,
so the behavior below is read from the built CLI bundle (`raw/b-glm/zcode.cjs`).

## 1. Lone UTF-16 surrogates in model requests

Upstream note: "Text containing special characters caused the conversation to freeze."

Evidence: function `toWellFormedModelRequest` (minified `vxa`), event name
`model.request.lone_surrogate_sanitized`, log text "Model request contained unpaired UTF-16
surrogates; replaced with U+FFFD". `AiSdkModelAdapter.projectLogicalRequest` calls it first and then
the existing history projection.

Trigger: a string with an unpaired surrogate (for example "\uD800" from a truncated emoji) reaches
the provider call. It cannot be encoded as UTF-8 JSON, the provider rejects the request, and the
turn does not recover.

Rules:

- `AiSdkModelAdapter.projectLogicalRequest` runs `toWellFormedModelRequest` and then
  `projectRequestHistory`. Both `generateText` and `streamText` go through it, once per logical
  request (retries reuse the projected request).
- Every string in `messages`, `tools` and `responseJsonSchema` is replaced with
  `String.prototype.toWellFormed()` (U+FFFD). The walk covers plain objects and arrays only and
  guards against cycles.
- Copy on write. The caller's objects are never mutated. A request with no lone surrogate is
  returned as the same object, and untouched subtrees keep their identity.
- When anything changed, log once at warn level with `event`, `querySource` (when it is a string)
  and `replacedStrings`.

Owner: `apps/zcode-cli/packages/adapters/src/model/runner.ts` (`toWellFormedModelRequest`).

## 2. Unreadable entries in the skills directory

Upstream note: "Fixed a crash when the skills directory contained unreadable entries."

Evidence: `scanSkillFilesUnderRoot` (minified `RY`) takes an `onEntryError(path, error)` option and
wraps the per-child SKILL.md probe in try/catch. The adapter (`skillFilesUnderRoot`) passes it for
non-plugin roots only, ignores `ENOTDIR`, and otherwise pushes a diagnostic with code
`skill_scan_failed`, severity `warning`, `path` set to the child directory, message from the error.

Trigger: one child of a user or project skills root cannot be probed (for example a directory with
mode 000, EACCES). The old scan rethrew, the adapter turned it into one root-level diagnostic and
dropped every skill in that root.

Rules:

- `scanSkillFilesUnderRoot` accepts `onEntryError`. With it, a failing child is reported and the scan
  continues. Without it the error is rethrown as before. Errors on the root itself still throw.
- `NodeSkillAdapter` wires it to the existing `skill_scan_failed` diagnostics. `ENOTDIR` is ignored.
- Plugin roots are excluded: they keep the old behavior (whole-root diagnostic from the catch).

## Rust port

No change needed. Rust strings are UTF-8 and cannot hold lone surrogates, so there is nothing to
sanitize. The Rust skill loader already skips unreadable entries.

## Acceptance

- A request with "\uD800" in a user message, a tool description and a JSON schema reaches the
  provider (anthropic and openai-compatible wire bodies, streaming and not) without the surrogate.
- A clean request is passed through with the same object identity and no log.
- A chmod 000 child under a user skills root yields one `skill_scan_failed` diagnostic for that
  child and the other skills still load. Plugin roots do not produce per-entry diagnostics.

Tests: `apps/zcode-cli/packages/adapters/tests/model-request-lone-surrogate.test.ts` and
`fork-skill-scan-entry-error.test.ts`, both in `scripts/fork-test-files.json`.
