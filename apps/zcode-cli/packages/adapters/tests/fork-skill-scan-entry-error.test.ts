import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { createNodeSkillAdapter } from "../src/skills/index.js";
import { scanSkillFilesUnderRoot } from "../src/skills/scan.js";

const canLockDirectories = process.platform !== "win32" && process.getuid?.() !== 0;

async function writeSkill(directory: string, name: string): Promise<void> {
  await mkdir(directory, { recursive: true });
  await writeFile(
    join(directory, "SKILL.md"),
    `---\nname: ${name}\ndescription: ${name} skill\n---\nBody\n`,
  );
}

function eacces(): NodeJS.ErrnoException {
  return Object.assign(new Error("EACCES: permission denied"), { code: "EACCES" });
}

describe("skill scan child entry errors", () => {
  it("rethrows a child entry error when no onEntryError is given", async () => {
    const root = await mkdtemp(join(tmpdir(), "zcode-scan-entry-"));
    try {
      await mkdir(join(root, "bad"));
      await expect(
        scanSkillFilesUnderRoot(root, {
          observe: async (path) => {
            if (path.includes("bad")) throw eacces();
            return path === root ? "directory" : "missing";
          },
        }),
      ).rejects.toMatchObject({ code: "EACCES" });
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it("reports the failing child and keeps scanning the others", async () => {
    const root = await mkdtemp(join(tmpdir(), "zcode-scan-entry-"));
    try {
      await mkdir(join(root, "good"));
      await mkdir(join(root, "bad"));
      const failures: string[] = [];
      const files = await scanSkillFilesUnderRoot(root, {
        onEntryError: (path) => failures.push(path),
        observe: async (path) => {
          if (path === root) return "directory";
          if (path.includes("bad")) throw eacces();
          return path.includes("good") ? "file" : "missing";
        },
      });
      expect(files).toEqual([join(root, "good", "SKILL.md")]);
      expect(failures).toEqual([join(root, "bad")]);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it.skipIf(!canLockDirectories)(
    "adapter turns an unreadable skill directory into a diagnostic and loads the rest",
    async () => {
      const root = await mkdtemp(join(tmpdir(), "zcode-scan-entry-"));
      const locked = join(root, "locked");
      try {
        await writeSkill(join(root, "good"), "good");
        await mkdir(locked);
        await chmod(locked, 0o000);
        const outcome = await createNodeSkillAdapter().discoverSkills({
          roots: [{ path: root, priority: 0, scope: "user", source: "zcode" }],
          workingDirectory: root,
        });
        expect(outcome.skills.map((skill) => skill.name)).toEqual(["good"]);
        expect(outcome.diagnostics).toEqual([
          expect.objectContaining({ code: "skill_scan_failed", severity: "warning", path: locked }),
        ]);
      } finally {
        await chmod(locked, 0o755).catch(() => {});
        await rm(root, { recursive: true, force: true });
      }
    },
  );

  it.skipIf(!canLockDirectories)(
    "plugin roots keep the whole-root failure instead of per-entry diagnostics",
    async () => {
      const root = await mkdtemp(join(tmpdir(), "zcode-scan-entry-"));
      const locked = join(root, "locked");
      try {
        await mkdir(locked);
        await chmod(locked, 0o000);
        const outcome = await createNodeSkillAdapter().discoverSkills({
          roots: [{ path: root, priority: 0, scope: "user", source: "plugin" }],
          workingDirectory: root,
        });
        expect(outcome.diagnostics.map((d) => d.path)).toEqual([root]);
      } finally {
        await chmod(locked, 0o755).catch(() => {});
        await rm(root, { recursive: true, force: true });
      }
    },
  );
});
