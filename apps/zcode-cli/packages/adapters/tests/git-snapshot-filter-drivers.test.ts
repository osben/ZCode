import { execFile as execFileCallback } from "node:child_process";
import { existsSync } from "node:fs";
import { chmod, mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { automaticGitEnv, resolveGitSnapshot } from "../src/context/git-snapshot.js";

const execFile = promisify(execFileCallback);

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
  return stdout.trim();
}

describe("automaticGitEnv extra config", () => {
  it("appends extra entries after the fixed ones and drops inherited config variables", () => {
    const base = { PATH: "/usr/bin", GIT_CONFIG_COUNT: "1", GIT_CONFIG_KEY_0: "a.b", GIT_CONFIG_VALUE_0: "c" };
    const plain = automaticGitEnv(base, "linux");
    const withExtra = automaticGitEnv(base, "linux", [["filter.x.clean", ""]]);
    const fixedCount = Number(plain.GIT_CONFIG_COUNT);
    expect(withExtra.GIT_CONFIG_COUNT).toBe(String(fixedCount + 1));
    expect(withExtra[`GIT_CONFIG_KEY_${fixedCount}`]).toBe("filter.x.clean");
    expect(withExtra[`GIT_CONFIG_VALUE_${fixedCount}`]).toBe("");
    expect(Object.values(withExtra)).not.toContain("a.b");
  });
});

const runnable = process.platform !== "win32" && (await gitAvailable());

describe.skipIf(!runnable)("git snapshot does not run configured filter drivers", () => {
  let root: string;
  let repo: string;
  let marker: string;

  beforeAll(async () => {
    root = await realpath(await mkdtemp(join(tmpdir(), "zcode-snapshot-filter-")));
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
  });

  afterAll(async () => {
    await rm(root, { recursive: true, force: true });
  });

  it("leaves the marker absent and still reports the change", async (context) => {
    await rm(marker, { force: true });
    await git(repo, ["status", "--short"]);
    // Control: plain git runs the filter here. Skip when this git does not.
    if (!existsSync(marker)) context.skip();
    await rm(marker, { force: true });

    const snapshot = await resolveGitSnapshot(repo);
    expect(snapshot.gitStatus).toBe("dirty");
    expect(snapshot.gitStatusLines?.join("\n")).toContain("a.txt");
    expect(existsSync(marker)).toBe(false);
  });
});
