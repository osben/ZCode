# Rust fork title numbering

## Rule

A fork's title is built from the parent's title, with no prefix:

- A parent title that ends in `(<digits>)` has that number raised by one: `Task(2)` becomes `Task(3)`, `Task(9)` becomes `Task(10)`.
- Any other parent title gets `(2)` appended with no space: `Task` becomes `Task(2)`.
- The number is arbitrary precision (`(99999999999999999999)` becomes `(100000000000000000000)`), and leading zeros are
  not kept (`Task(007)` becomes `Task(8)`).
- Only the last suffix counts: `Task(1)(2)` becomes `Task(1)(3)`; digits that are not inside a closing `(...)` are
  part of the body. A title that already starts with `Fork of` is an ordinary title.
- The parent's own row is the only input. Nothing queries sibling forks, so repeated forks of one parent share a title.
- A selection side chat keeps its fixed title `Selection side chat`.
- A parent with no title yet (the Rust session row exists before the first input) uses the placeholder
  `Untitled session` as its title, then follows the rules above.
- The title source stays `generated`.

## Reference

Node `apps/zcode-cli/packages/core/src/runtime/session-fork-commit/builders.ts` `buildForkedSessionInput`:
`parentSession.title.replace(/(?:\((\d+)\))?$/, (_, n) => "(" + (BigInt(n ?? 1) + 1n) + ")")`. The design note is
`docs/superpowers/specs/2026-07-08-fork-session-title-design.md` ("Current naming rule").

## Before

Rust wrote `Fork of <parent title>` in the two places that create a fork row (`session` `fork.rs` for `--fork-session`,
`node-store` `fork.rs` for the desktop fork) and in the in-memory test store. The desktop E2E case
`conversation-session-fork-cold-start-membership` expects `Fork Cold Start E2E(2)` and failed on the title wait on Rust
only (Node passes).

## Owner

One function, `rust_cli_kernel_api::title::fork_title`, used by all three.

## Acceptance

- `kernel-api` `title_tests.rs`: the cases above, including the big number and the leading zeros.
- `session` `fork_tests.rs`, `node-store` `fork_tests.rs`: a stored fork row carries the numbered title.
- Desktop E2E `conversation-session-fork-cold-start-membership`, Rust runtime (box).
