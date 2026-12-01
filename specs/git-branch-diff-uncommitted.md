# Branch comparison includes uncommitted files

## Background

Upstream ZCode 4.1.2 changed the Review "branch" source so that unpushed-change statistics
count uncommitted work. Evidence in the 4.1.2 desktop host bundle (`out/host/index.js`):
`resolveBranchComparisonBase`, `compareRestoredBranchFile`, the temp dir prefix
`git-branch-diff-`, the summary "Branch base content is not previewable." and the error
"Cannot compare a restored file with unreadable branch base content.". The 4.0.0 bundle
used `git diff --numstat <upstream>...HEAD` and returned an unavailable diff with
"Current branch does not have an upstream branch." when no upstream was set.

## Contract

Owner: `createGitCliRepo` in `packages/services/src/git/repo/gitCliRepo.ts`
(`getBranchComparison`, `getDiff` with `sourceId: "branch"`). No UI, protocol or copy change.

Comparison base (`resolveBranchComparisonBase`):

1. With a tracking branch: `git merge-base <tracking> HEAD`. A failure throws.
2. Without one: `HEAD` when `git rev-parse --verify --quiet HEAD` succeeds.
3. Unborn HEAD: the empty tree, from `git hash-object -t tree <null device>`.

Statistics (`getBranchComparison`):

- `git diff --numstat -z --find-renames <base> --` compares the working tree with the base,
  so committed-unpushed and uncommitted tracked changes both count.
- Untracked files are added from the status snapshot's `untrackedStats` with kind `added`.
- An untracked path that also shows in the numstat (tracked in the base, deleted and then
  recreated untracked) is recomputed against a throwaway index (see "Restored files" below).
- Fork addition, not in 4.1.2 (it matches map keys only): when an untracked path is the source
  of a detected rename (`old.txt -> new.txt` committed, `old.txt` recreated untracked), the rename
  is split. `new.txt` becomes an addition (counted with `--no-renames`) and `old.txt` is compared
  against the base blob like any restored file.
- `readWorkingTreePreviewContent` uses `lstat`, so a symlink is never previewed as its
  destination file's content.
- With no tracking branch the comparison is still computed; `comparisonLabel` stays `null`
  and `baseRef` is `null`. The old early return for a missing upstream is removed.

Single-file diff (`getDiff`, `sourceId: "branch"`):

- Patch is `git diff --no-color --binary --find-renames <base> -- <path>`.
- Contents: before is the base blob, after is the working tree file.
- Untracked path: when the base blob is unreadable, a non-empty patch yields the unavailable
  summary "Branch base content is not previewable."; an empty patch falls through to the
  `unstaged` diff of the untracked file. When the base blob is readable the patch comes from
  the throwaway index (see "Restored files" below).
- The "Current branch does not have an upstream branch." error is gone.

Restored files (fork design, replaces the 4.1.2 temp-copy comparison): in a temp dir,
`git read-tree <base>` fills an index file selected with `GIT_INDEX_FILE`, then
`git diff --numstat -z -- <path>` (stats) or `git diff --no-color --binary -- <path>` (patch)
runs with the same variable. Git compares the base blob with its real mode and symlink type
against the working file converted by the repo attributes (for example `working-tree-encoding`),
so an identical restored file, executable or symlink reports no change. No blob bytes pass
through JS, no objects are written, and the user's `.git/index` is never touched (tested).
Both commands go through the command provider, which accepts an `env` option.

Git safety flags (`--no-ext-diff`, `--no-textconv`, `core.fsmonitor=`) stay with the command
provider; this change adds none and does not edit it.

## Acceptance

- Repo with upstream, one committed-unpushed file, one modified uncommitted file and one
  untracked file: all three appear with correct line counts.
- Repo without upstream: comparison uses `HEAD`, no error.
- Unborn HEAD: base is the empty tree, files show as added.
- Missing tracking ref still rejects (see `git-refresh-resilience.md`). The error now comes
  from `git merge-base` ("Not a valid object name ...") instead of `git diff` ("bad revision").
