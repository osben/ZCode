import { execFile } from "node:child_process";
import { mkdtemp, readFile, rm, symlink, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { describe, expect, it, onTestFinished } from "vitest";
import { createGitCliRepo } from "../src/git/repo/gitCliRepo.js";
import { getGitCommandEnv } from "../src/git/config.js";

const execGit = promisify(execFile);

async function createRepo() {
  const workspacePath = await mkdtemp(join(tmpdir(), "zcode-branch-diff-"));
  onTestFinished(() => rm(workspacePath, { recursive: true, force: true }));
  const git = (args: string[]) =>
    execGit("git", args, { cwd: workspacePath, env: getGitCommandEnv() });
  await git(["init", "-b", "main"]);
  await git(["config", "user.name", "ZCode Tester"]);
  await git(["config", "user.email", "tester@example.com"]);
  return { workspacePath, git };
}

function byPath(changes: { path: string; added: number; removed: number; kind: string }[]) {
  return new Map(changes.map((change) => [change.path, change]));
}

describe("branch comparison with uncommitted work", () => {
  it("counts committed-unpushed, modified and untracked files against the upstream", async () => {
    const { workspacePath, git } = await createRepo();
    await writeFile(join(workspacePath, "modified.txt"), "one\ntwo\n");
    await git(["add", "."]);
    await git(["commit", "-m", "baseline"]);
    await git(["remote", "add", "origin", "."]);
    await git(["update-ref", "refs/remotes/origin/main", "HEAD"]);
    await git(["branch", "--set-upstream-to=origin/main", "main"]);
    await writeFile(join(workspacePath, "committed.txt"), "a\nb\nc\n");
    await git(["add", "committed.txt"]);
    await git(["commit", "-m", "unpushed"]);
    await writeFile(join(workspacePath, "modified.txt"), "one\ntwo\nthree\nfour\n");
    await writeFile(join(workspacePath, "untracked.txt"), "x\ny\n");

    const repo = createGitCliRepo();
    const comparison = await repo.getBranchComparison(workspacePath);
    const changes = byPath(comparison.changes);
    expect(changes.get("committed.txt")).toMatchObject({
      added: 3,
      removed: 0,
      kind: "added",
    });
    expect(changes.get("modified.txt")).toMatchObject({ added: 2, removed: 0 });
    expect(changes.get("untracked.txt")).toMatchObject({
      added: 2,
      removed: 0,
      kind: "added",
    });
    expect(comparison.baseRef).toBe("origin/main");
  });

  it("recomputes an untracked file that exists in the base against the base content", async () => {
    const { workspacePath, git } = await createRepo();
    await writeFile(join(workspacePath, "restored.txt"), "one\ntwo\n");
    await git(["add", "."]);
    await git(["commit", "-m", "baseline"]);
    await git(["remote", "add", "origin", "."]);
    await git(["update-ref", "refs/remotes/origin/main", "HEAD"]);
    await git(["branch", "--set-upstream-to=origin/main", "main"]);
    await git(["rm", "-q", "restored.txt"]);
    await git(["commit", "-m", "remove"]);
    await writeFile(join(workspacePath, "restored.txt"), "one\ntwo\nthree\n");

    const comparison = await createGitCliRepo().getBranchComparison(workspacePath);
    expect(byPath(comparison.changes).get("restored.txt")).toMatchObject({
      added: 1,
      removed: 0,
    });
  });

  it("falls back to HEAD without an upstream and reports no error", async () => {
    const { workspacePath, git } = await createRepo();
    await writeFile(join(workspacePath, "tracked.txt"), "one\n");
    await git(["add", "."]);
    await git(["commit", "-m", "baseline"]);
    await writeFile(join(workspacePath, "tracked.txt"), "one\ntwo\n");
    await writeFile(join(workspacePath, "new.txt"), "n\n");

    const repo = createGitCliRepo();
    const comparison = await repo.getBranchComparison(workspacePath);
    expect(comparison.baseRef).toBeNull();
    expect(comparison.comparisonLabel).toBeNull();
    const changes = byPath(comparison.changes);
    expect(changes.get("tracked.txt")).toMatchObject({ added: 1, removed: 0 });
    expect(changes.get("new.txt")).toMatchObject({
      added: 1,
      removed: 0,
      kind: "added",
    });

    const diff = await repo.getDiff({
      workspacePath,
      path: "tracked.txt",
      sourceId: "branch",
    });
    expect(diff.availability).toBe("patch");
    expect(diff.summary ?? "").not.toContain("upstream");
    expect(diff.beforeContent).toBe("one\n");
    expect(diff.afterContent).toBe("one\ntwo\n");
  });

  it("uses the empty tree as base when HEAD is unborn", async () => {
    const { workspacePath, git } = await createRepo();
    await writeFile(join(workspacePath, "staged.txt"), "s1\ns2\n");
    await git(["add", "staged.txt"]);
    await writeFile(join(workspacePath, "untracked.txt"), "u\n");

    const comparison = await createGitCliRepo().getBranchComparison(workspacePath);
    const changes = byPath(comparison.changes);
    expect(changes.get("staged.txt")).toMatchObject({
      added: 2,
      removed: 0,
      kind: "added",
    });
    expect(changes.get("untracked.txt")).toMatchObject({
      added: 1,
      removed: 0,
      kind: "added",
    });
  });

  it("reconciles a rename whose source path is recreated untracked", async () => {
    const { workspacePath, git } = await createRepo();
    await writeFile(join(workspacePath, "old.txt"), "one\ntwo\nthree\n");
    await git(["add", "."]);
    await git(["commit", "-m", "baseline"]);
    await git(["remote", "add", "origin", "."]);
    await git(["update-ref", "refs/remotes/origin/main", "HEAD"]);
    await git(["branch", "--set-upstream-to=origin/main", "main"]);
    await git(["mv", "old.txt", "new.txt"]);
    await git(["commit", "-m", "rename"]);
    await writeFile(join(workspacePath, "old.txt"), "one\ntwo\nthree\nfour\n");

    const comparison = await createGitCliRepo().getBranchComparison(workspacePath);
    const changes = byPath(comparison.changes);
    expect(changes.get("new.txt")).toMatchObject({ added: 3, removed: 0, kind: "added" });
    expect(changes.get("old.txt")).toMatchObject({ added: 1, removed: 0 });
  });

  it("compares a restored non-UTF-8 file by its original bytes", async () => {
    const { workspacePath, git } = await createRepo();
    const bytes = Buffer.from([0x63, 0x61, 0x66, 0xe9, 0x0a]);
    await writeFile(join(workspacePath, "latin1.txt"), bytes);
    await git(["add", "."]);
    await git(["commit", "-m", "baseline"]);
    await git(["remote", "add", "origin", "."]);
    await git(["update-ref", "refs/remotes/origin/main", "HEAD"]);
    await git(["branch", "--set-upstream-to=origin/main", "main"]);
    await git(["rm", "-q", "latin1.txt"]);
    await git(["commit", "-m", "remove"]);
    await writeFile(join(workspacePath, "latin1.txt"), bytes);

    const comparison = await createGitCliRepo().getBranchComparison(workspacePath);
    expect(byPath(comparison.changes).has("latin1.txt")).toBe(false);
  });

  async function createRestoredRepo(
    prepare: (workspacePath: string, git: (args: string[]) => Promise<unknown>) => Promise<void>,
    removePath: string,
    restore: (workspacePath: string) => Promise<void>,
  ) {
    const { workspacePath, git } = await createRepo();
    await prepare(workspacePath, git);
    await git(["add", "."]);
    await git(["commit", "-m", "baseline"]);
    await git(["remote", "add", "origin", "."]);
    await git(["update-ref", "refs/remotes/origin/main", "HEAD"]);
    await git(["branch", "--set-upstream-to=origin/main", "main"]);
    await git(["rm", "-q", removePath]);
    await git(["commit", "-m", "remove"]);
    await restore(workspacePath);
    return workspacePath;
  }

  it.skipIf(process.platform === "win32")(
    "reports no change for a restored executable with identical content and mode",
    async () => {
      const workspacePath = await createRestoredRepo(
        async (dir) => {
          await writeFile(join(dir, "run.sh"), "#!/bin/sh\necho hi\n", { mode: 0o755 });
        },
        "run.sh",
        async (dir) => {
          await writeFile(join(dir, "run.sh"), "#!/bin/sh\necho hi\n", { mode: 0o755 });
        },
      );
      const comparison = await createGitCliRepo().getBranchComparison(workspacePath);
      expect(byPath(comparison.changes).has("run.sh")).toBe(false);
    },
  );

  it.skipIf(process.platform === "win32")(
    "reports no change for a restored symlink with an identical target",
    async () => {
      const workspacePath = await createRestoredRepo(
        async (dir) => {
          await writeFile(join(dir, "target.txt"), "t\n");
          await symlink("target.txt", join(dir, "link.txt"));
        },
        "link.txt",
        async (dir) => {
          await symlink("target.txt", join(dir, "link.txt"));
        },
      );
      const comparison = await createGitCliRepo().getBranchComparison(workspacePath);
      expect(byPath(comparison.changes).has("link.txt")).toBe(false);
    },
  );

  it("reports no change for a restored file with a UTF-16LE working-tree-encoding", async () => {
    const { workspacePath, git } = await createRepo();
    await writeFile(
      join(workspacePath, ".gitattributes"),
      "*.u16 working-tree-encoding=UTF-16LE\n",
    );
    // UTF-16LE forbids a BOM, so the working file is raw little-endian code units.
    const utf16 = (text: string) => Buffer.from(text, "utf16le");
    await writeFile(join(workspacePath, "doc.u16"), utf16("hello\n"));
    try {
      await git(["add", "."]);
      await git(["commit", "-m", "baseline"]);
    } catch {
      return; // git without iconv support
    }
    await git(["remote", "add", "origin", "."]);
    await git(["update-ref", "refs/remotes/origin/main", "HEAD"]);
    await git(["branch", "--set-upstream-to=origin/main", "main"]);
    await git(["rm", "-q", "doc.u16"]);
    await git(["commit", "-m", "remove"]);
    await writeFile(join(workspacePath, "doc.u16"), utf16("hello\n"));

    const comparison = await createGitCliRepo().getBranchComparison(workspacePath);
    expect(byPath(comparison.changes).has("doc.u16")).toBe(false);
  });

  it("never writes the user's index while comparing restored files", async () => {
    const workspacePath = await createRestoredRepo(
      async (dir) => {
        await writeFile(join(dir, "r.txt"), "one\n");
      },
      "r.txt",
      async (dir) => {
        await writeFile(join(dir, "r.txt"), "one\ntwo\n");
      },
    );
    const indexPath = join(workspacePath, ".git", "index");
    const before = await readFile(indexPath);
    const repo = createGitCliRepo();
    const comparison = await repo.getBranchComparison(workspacePath);
    expect(byPath(comparison.changes).get("r.txt")).toMatchObject({ added: 1, removed: 0 });
    const diff = await repo.getDiff({ workspacePath, path: "r.txt", sourceId: "branch" });
    expect(diff.patch).toContain("+two");
    expect((await readFile(indexPath)).equals(before)).toBe(true);
  });

  it.skipIf(process.platform === "win32")(
    "does not follow a tracked symlink when previewing the branch source",
    async () => {
      const { workspacePath, git } = await createRepo();
      await writeFile(join(workspacePath, "target.txt"), "destination content\n");
      await writeFile(join(workspacePath, "other.txt"), "other content\n");
      await symlink("target.txt", join(workspacePath, "link.txt"));
      await git(["add", "."]);
      await git(["commit", "-m", "baseline"]);
      await unlink(join(workspacePath, "link.txt"));
      await symlink("other.txt", join(workspacePath, "link.txt"));

      const diff = await createGitCliRepo().getDiff({
        workspacePath,
        path: "link.txt",
        sourceId: "branch",
      });
      // getDiff resolves the path through realpath, so the link itself is not reachable here and
      // this stays a guard: the destination file's content must never be shown as the link content.
      expect(diff.afterContent ?? null).not.toBe("other content\n");
    },
  );

  it("previews an untracked file through the branch source", async () => {
    const { workspacePath, git } = await createRepo();
    await writeFile(join(workspacePath, "base.txt"), "b\n");
    await git(["add", "."]);
    await git(["commit", "-m", "baseline"]);
    await writeFile(join(workspacePath, "fresh.txt"), "f1\nf2\n");
    await unlink(join(workspacePath, "base.txt"));

    const diff = await createGitCliRepo().getDiff({
      workspacePath,
      path: "fresh.txt",
      sourceId: "branch",
    });
    expect(diff.availability).toBe("patch");
    expect(diff.patch).toContain("+f1");
  });
});
