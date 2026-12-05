# Read-only policy: uniq output file

## Background

`uniq INPUT OUTPUT` writes OUTPUT. The Node CLI and the Rust port both listed `uniq` as read-only with any
arguments, so `uniq in.txt out.txt` ran without approval.

Upstream 4.1.2 (CLI bundle `raw/b-glm/zcode.cjs`) closes this:

- `["uniq", { safeFlags: P4o, additionalCommandIsDangerousCallback: OIt }]` (`OIt` is registered as `uniqCommandIsDangerous`).
- `P4o` safe flags: `-D -c -d -i -u -z` (none), `-f -s -w` (number), `--all-repeated` and `--group`
  (optional string), `--check-chars --skip-chars --skip-fields` (number), `--count --help --ignore-case
--repeated --unique --version --zero-terminated` (none).
- The glob-sensitive command set `new Set(["iconv","tar","uniq","unzip","xxd","zipinfo"])` now contains `uniq`.

## Callback rules (mirrors `OIt`)

Walk the arguments after `uniq`:

1. If one operand was already seen, any further argument is dangerous.
2. `--` is dangerous when more than one argument follows it.
3. An argument starting with `-` (other than a lone `-`) must match `^-[a-zA-Z0-9_-]`, else dangerous.
4. `-f -s -w --skip-fields --skip-chars --check-chars` (exact spelling, no `=`) need a next argument made of
   digits only, else dangerous. `--opt=value` forms are not value flags here and pass the callback.
5. Anything else is the first operand.

An unquoted glob anywhere in the command makes it not read-only. Redirects stay governed by the generic
redirect check.

## State owners

Node: `bash-readonly-policy-simple-commands.ts` (entry), `bash-readonly-policy-callbacks.ts` (callback),
`bash-readonly-policy-flags-file.ts` (flags), `bash-readonly-policy-argv.ts` (glob set).
Rust: `readonly-policy.json` (entry and flags, callback `uniqCommandIsDangerous`), `readonly/callbacks.rs`,
`readonly/argv.rs` (glob set).

## Acceptance

Node and Rust agree on the same cases. Read-only: `uniq file`, `uniq -c file`, `sort x | uniq -c`,
`uniq -f 2 file`, `uniq -- file`, quoted glob. Not read-only: `uniq in out`, `uniq -- in out`, `uniq file -c`,
`uniq --output=x file`, `uniq -f x file`, `uniq *.txt`, `uniq in > out`.
Tests: `apps/zcode-cli/packages/core/tests/uniq-readonly.test.ts` (fork manifest) and
`packages/rust-cli/crates/policy/src/shell/readonly_tests.rs`.
