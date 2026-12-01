# Rust Bash hard-timeout text (desktop)

## Rule

A foreground Bash command that hits its timeout and is not moved to the background is a failed result.
Its model-visible text is:

    Exit code <code>
    Command timed out after <duration>
    <output, trailing whitespace stripped>

The timeout line comes before the output, the output keeps its leading blank lines, and there is no
`<error>Command was aborted before completion</error>` marker. A 50 ms timeout reads `0s`.

## Reference

Node `apps/zcode-cli/packages/core/src/tool/handlers/bash-model-content.ts`, `formatProviderErrorContent`:
status `timed_out` with a nonzero exit code is a provider error and joins `[stderr, stdout]`. The abort marker
only comes from `formatStderrForModel`, which a provider error never reaches. Pinned in Node by
`apps/zcode-cli/packages/core/tests/bash-result-mapping.test.ts` (hard timeout without the aborted tag).

## History

The Rust desktop path (`bash_output::aborted`, #387) followed an older Node shape that put the abort line after the
output. The v4.0.0 Node source and the `background` E2E case BG39 (`E2E_BG39_SLEEP_HARD_TIMEOUT`) expect the shape above.

## Acceptance

- `bash_output_tests.rs` `a_desktop_timeout_reads_the_timeout_line_without_an_abort_marker`.
- Desktop E2E `background`, case "first-token sleep foreground Bash timeout does not move to background", Rust runtime.
