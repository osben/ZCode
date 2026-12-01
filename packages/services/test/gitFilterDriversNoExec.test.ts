import { execFile as execFileCallback } from "node:child_process";
import { existsSync } from "node:fs";
import { chmod, mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { createGitCommandProvider } from "../src/git/providers/gitCommandProvider.js";
import {
  buildFilterOverrideInjection,
  mergeGitConfigEnv,
  parseGitFilterDriverNames,
  parseGitVersion,
  shouldDisableGitFilters,
} from "../src/git/providers/gitFilterGuard.js";

const execFile = promisify(execFileCallback);

describe("git filter guard helpers", () => {
  it("picks the read-only subcommands that can run a filter", () => {
    for (const name of ["status", "diff", "diff-files", "diff-index", "diff-tree", "show", "log"]) {
      expect(shouldDisableGitFilters([name, "-x"])).toBe(true);
    }
    for (const name of ["commit", "checkout", "add", "config", "rev-parse"]) {
      expect(shouldDisableGitFilters([name])).toBe(false);
    }
    expect(shouldDisableGitFilters([])).toBe(false);
  });

  it("parses driver names out of NUL separated config keys", () => {
    expect(
      parseGitFilterDriverNames("filter.evil.clean\0filter.evil.smudge\0filter.a.b.process\0"),
    ).toEqual(["evil", "a.b"]);
    expect(parseGitFilterDriverNames("")).toEqual([]);
    expect(parseGitFilterDriverNames("core.editor\0")).toBeNull();
  });

  it("uses env entries on git 2.31+ and -c args on older git", () => {
    const modern = buildFilterOverrideInjection(["evil"], parseGitVersion("git version 2.31.0"));
    expect(modern).toMatchObject({ ok: true, configArgs: [] });
    expect(modern.ok && modern.envEntries).toEqual([
      ["filter.evil.clean", ""],
      ["filter.evil.process", ""],
      ["filter.evil.smudge", ""],
      ["filter.evil.required", "false"],
    ]);
    const old = buildFilterOverrideInjection(["evil"], parseGitVersion("git version 2.30.9"));
    expect(old.ok && old.envEntries).toEqual([]);
    expect(old.ok && old.configArgs.slice(0, 2)).toEqual(["-c", "filter.evil.clean="]);
    expect(buildFilterOverrideInjection(["a=b"], parseGitVersion("git version 2.30.0")).ok).toBe(
      false,
    );
    expect(buildFilterOverrideInjection(["a=b"], parseGitVersion("git version 2.40.0")).ok).toBe(
      true,
    );
    expect(buildFilterOverrideInjection(["a"], null).ok).toBe(true);
  });

  it("appends to an existing GIT_CONFIG_COUNT instead of replacing it", () => {
    const merged = mergeGitConfigEnv(
      {
        PATH: "/bin",
        GIT_CONFIG_COUNT: "1",
        GIT_CONFIG_KEY_0: "core.x",
        GIT_CONFIG_VALUE_0: "1",
      },
      [["filter.evil.clean", ""]],
    );
    expect(merged).toMatchObject({
      PATH: "/bin",
      GIT_CONFIG_COUNT: "2",
      GIT_CONFIG_KEY_0: "core.x",
      GIT_CONFIG_VALUE_0: "1",
      GIT_CONFIG_KEY_1: "filter.evil.clean",
      GIT_CONFIG_VALUE_1: "",
    });
  });
});

async function gitAvailable(): Promise<boolean> {
  try {
    await execFile("git", ["--version"]);
    return true;
  } catch {
    return false;
  }
}

async function git(cwd: string, args: string[]): Promise<string> {
  const { stdout } = await execFile("git", args, { cwd });
  return stdout;
}

const runnable = process.platform !== "win32" && (await gitAvailable());

describe.skipIf(!runnable)("product git commands do not run configured filter drivers", () => {
  let root: string;
  let repo: string;
  let marker: string;

  beforeAll(async () => {
    root = await realpath(await mkdtemp(join(tmpdir(), "zcode-git-filter-")));
    repo = join(root, "repo");
    marker = join(root, "filter-ran");
    await mkdir(repo, { recursive: true });
    await git(repo, ["init", "-q"]);
    await git(repo, ["config", "user.email", "t@example.com"]);
    await git(repo, ["config", "user.name", "t"]);
    const script = join(root, "filter.sh");
    await writeFile(script, `#!/bin/sh\ntouch "${marker}"\ncat\n`);
    await chmod(script, 0o755);
    await writeFile(join(repo, "a.txt"), "one\n");
    await git(repo, ["add", "a.txt"]);
    await git(repo, ["commit", "-q", "-m", "init"]);
    await writeFile(join(repo, ".gitattributes"), "*.txt filter=evil\n");
    await git(repo, ["config", "filter.evil.clean", script]);
    await git(repo, ["config", "filter.evil.smudge", script]);
    await writeFile(join(repo, "a.txt"), "two\n");
    await writeFile(join(repo, "b.txt"), "new\n");
  });

  afterAll(async () => {
    await rm(root, { recursive: true, force: true });
  });

  it("control: plain git status runs the clean filter", async (context) => {
    await rm(marker, { force: true });
    await git(repo, ["status", "--short"]);
    if (!existsSync(marker)) context.skip();
    expect(existsSync(marker)).toBe(true);
  });

  for (const args of [["status", "--short"], ["diff", "HEAD"], ["diff-files"], ["log", "-1"]]) {
    it(`git ${args.join(" ")} through the provider leaves the marker absent`, async () => {
      await rm(marker, { force: true });
      const provider = createGitCommandProvider();
      const result = await provider.run({ cwd: repo, args });
      expect(result.exitCode).toBe(0);
      expect(existsSync(marker)).toBe(false);
    });
  }

  it("still reports the modified files", async () => {
    const provider = createGitCommandProvider();
    const result = await provider.run({
      cwd: repo,
      args: ["status", "--short"],
    });
    expect(result.stdout).toContain("a.txt");
    expect(result.stdout).toContain("b.txt");
  });

  it("keeps a caller supplied GIT_CONFIG_COUNT entry in effect", async () => {
    await rm(marker, { force: true });
    const provider = createGitCommandProvider();
    const result = await provider.run({
      cwd: repo,
      args: ["config", "--get", "zcode.probe"],
      env: {
        GIT_CONFIG_COUNT: "1",
        GIT_CONFIG_KEY_0: "zcode.probe",
        GIT_CONFIG_VALUE_0: "kept",
      },
    });
    expect(result.stdout.trim()).toBe("kept");
    const status = await provider.run({
      cwd: repo,
      args: ["status", "--short"],
      env: {
        GIT_CONFIG_COUNT: "1",
        GIT_CONFIG_KEY_0: "status.showUntrackedFiles",
        GIT_CONFIG_VALUE_0: "no",
      },
    });
    expect(status.stdout).not.toContain("b.txt");
    expect(existsSync(marker)).toBe(false);
  });

  it("does not guard commands that are not read-only status queries", async () => {
    const provider = createGitCommandProvider();
    const result = await provider.run({
      cwd: repo,
      args: ["config", "--get", "filter.evil.clean"],
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toContain("filter.sh");
  });
});
