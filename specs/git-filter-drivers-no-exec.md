# Automatic git calls do not run filter drivers

## Background

Upstream ZCode 4.1.2 changelog: opening repositories configured with Git filters no longer
triggers external programs. A repository can set `filter.<name>.clean`, `smudge` or `process` to a
program and attach it with `.gitattributes`. Plain `git status` or `git diff` then runs that
program.

Evidence in the 4.1.2 bundles:

- Desktop host (`host/index.js`): `createGitCommandProvider` has `shouldDisableGitFilters` (status,
  diff, diff-files, diff-index, diff-tree, show, log), a probe
  `git config --includes --null --name-only --get-regexp '^filter\..*\.(clean|smudge|process|required)$'`,
  `parseGitFilterDriverNames`, `buildDisabledFilterConfigEntries` (clean, process, smudge set to
  empty, required set to false), `buildFilterOverrideInjection` (env entries when
  `supportsGitConfigCount`, i.e. git >= 2.31, otherwise `-c` arguments; refuses a driver name with
  `=` on older git), `mergeGitConfigEnv` (appends after an existing `GIT_CONFIG_COUNT`), and a
  per-cwd coalesced probe (`probeConfiguredFilterDrivers`).
- CLI bundle (`zcode.cjs`): `readHardenedGitStatusOutput`, `parseSnapshotGitFilterDrivers`,
  `buildDisabledFilterConfigPairs`, `supportsSnapshotGitConfigCount`. Used for the status
  snapshot only.

## Rules

1. Before a guarded command the configured driver names are probed. Exit 0 gives names, exit 1
   means none.
2. The probe failing (timeout, truncated output, exit code other than 0 or 1, unparsable keys)
   means the command does not run (fail closed). Desktop returns a failure result; the CLI
   snapshot and Rust return empty output.
3. For each driver: clean and process and smudge are set to empty, required to false, for this one
   call only. The repository config is not changed.
4. Git >= 2.31: env entries appended after any `GIT_CONFIG_COUNT` entries already present.
   Older git: `-c` arguments. A driver name containing `=` on older git refuses the command.
   The Node CLI additionally passes `-c` for names without `=`, as upstream does.
5. Concurrent desktop probes in the same cwd share one process, unless the caller passes its own
   env.

## Where it applies (this repository)

| Place                                                                                   | Change                                                                                                                                            |
| --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `packages/services/src/git/providers/gitCommandProvider.ts` and new `gitFilterGuard.ts` | Guard for the seven subcommands above, for every caller of the provider.                                                                          |
| `gitEnvironmentProvider.ts`                                                             | Also records the git version for rule 4.                                                                                                          |
| `apps/zcode-cli/packages/adapters/src/context/git-snapshot.ts`                          | The status call of the snapshot goes through the probe. `log`, `symbolic-ref`, `show-ref`, `config user.name` are not guarded (same as upstream). |
| `packages/rust-cli/crates/env-local/src/git_filters.rs`                                 | Shared guard. Used by `git.rs` (status, log, diff) and `worktree.rs` `Git::run`.                                                                  |

Rust extras: `git.rs` status, log and diff commands did not carry `core.hooksPath` and
`core.fsmonitor` overrides; they do now. The two `diff` calls also get `--no-ext-diff
--no-textconv`, matching the Node desktop provider. This is not confirmed as an upstream Rust
change (upstream has no Rust).

## Left alone on purpose

User-initiated operations that need the filters to do their job: `commit`, `add`, `checkout`,
`worktree add`, `branch`, `fetch`. They are not in the guarded list. Upstream did not list them
either. In the Rust `worktree.rs` only `status --porcelain` (the unsaved-work check) is guarded.

## Acceptance

- Temp repo with `filter.evil.clean` and `smudge` pointing to a script that writes a marker, and
  `.gitattributes` using it. A control step proves plain `git status` writes the marker (the test
  skips or fails if it does not). After the automatic status or diff the marker does not exist and
  the changed files are still reported.
- Node desktop: `packages/services/test/gitFilterDriversNoExec.test.ts`.
- Node CLI: `apps/zcode-cli/packages/adapters/tests/git-snapshot-filter-drivers.test.ts`.
- Rust: `git_filters_tests.rs`, `git_tests.rs`, `worktree_tests.rs` in `env-local`.
- A caller-supplied `GIT_CONFIG_COUNT` entry stays in effect.
