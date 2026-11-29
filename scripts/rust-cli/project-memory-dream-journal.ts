// The journal section of the Dream goldens: Node's real dream-journal/journal.ts over temporary directories.
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  beginDreamJournalRun,
  listDreamJournalRuns,
  recordDreamJournalSkip,
} from "../../apps/zcode-cli/packages/core/src/memory/dream-journal/journal.ts";

function newRoot(): string {
  return mkdtempSync(join(tmpdir(), "zcode-dream-golden-"));
}

// ---------------------------------------------------------------- journal

const REAL_TIME = Date.UTC(2026, 10, 29, 12, 0, 0);

/** The run files of a directory as parsed JSON, ids and the item ids replaced by symbols, newest first. */
function dump(memoryRoot: string): unknown[] {
  const directory = join(memoryRoot, ".fork_dream-journal");
  let names: string[];
  try {
    names = readdirSync(directory).sort();
  } catch {
    return [];
  }
  const files = names.map((name) => ({
    name,
    value: safeParse(readFileSync(join(directory, name), "utf8")),
  }));
  return files.map(({ name, value }) => {
    const run = value as { id?: string; items?: { id?: string }[] } | undefined;
    const normalized = run && typeof run === "object" ? JSON.parse(JSON.stringify(run)) : run;
    if (normalized && typeof normalized === "object") {
      if (typeof normalized.id === "string") normalized.id = "$RUN";
      for (const item of normalized.items ?? []) if (typeof item.id === "string") item.id = "$ITEM";
    }
    return { name: name.replace(/^[0-9a-f-]{36}/u, "$RUN"), run: normalized };
  });
}

function safeParse(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return `<unparsable:${text}>`;
  }
}

async function reader(path: string): Promise<string | null> {
  try {
    return readFileSync(path, "utf8");
  } catch {
    return null;
  }
}

export async function journalScenarios(): Promise<unknown[]> {
  const out: unknown[] = [];
  const at = (offset: number) => new Date(REAL_TIME + offset);

  // 1. A learned run: one file updated, one created, one deleted, one touched without a change, one created and removed.
  {
    const root = newRoot();
    try {
      writeFileSync(join(root, "a.md"), "old a");
      writeFileSync(join(root, "gone.md"), "gone body");
      writeFileSync(join(root, "same.md"), "same body");
      mkdirSync(join(root, "nested"));
      writeFileSync(join(root, "nested", "n.md"), "old n");
      const handle = await beginDreamJournalRun({
        memoryRoot: root,
        trigger: "manual",
        now: at(0),
        readMemoryFile: reader,
      });
      for (const file of ["a.md", "b.md", "gone.md", "same.md", "temp.md", "nested/n.md"])
        await handle.snapshotBeforeFirstTouch(join(root, file));
      // The second snapshot of a file is a no-op, the first call counts.
      writeFileSync(join(root, "a.md"), "changed a");
      await handle.snapshotBeforeFirstTouch(join(root, "a.md"));
      writeFileSync(join(root, "b.md"), "new b");
      rmSync(join(root, "gone.md"));
      writeFileSync(join(root, "same.md"), "other");
      writeFileSync(join(root, "same.md"), "same body");
      writeFileSync(join(root, "temp.md"), "x");
      rmSync(join(root, "temp.md"));
      writeFileSync(join(root, "nested", "n.md"), "new n");
      let refused: string[] = [];
      for (const bad of [
        join(root, ".fork_dream-journal", "x.md"),
        join(root, ".FORK_DREAM-JOURNAL", "x.md"),
        "/elsewhere/x.md",
        root,
      ]) {
        try {
          await handle.snapshotBeforeFirstTouch(bad);
          refused.push("accepted");
        } catch (error) {
          refused.push((error as Error).message);
        }
      }
      const run = await handle.finalize({ status: "succeeded", now: at(1000) });
      // A second finalize replaces the outcome and re-reads `after` (the commit failure path).
      const again = await handle.finalize({
        status: "failed",
        reasonCode: "commit_failed",
        now: at(2000),
      });
      out.push({
        name: "learned run",
        files: dump(root),
        refused,
        firstOutcome: run.outcome,
        secondOutcome: again.outcome,
      });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  // 2. A run that changed nothing, and a failed run with its reason.
  {
    const root = newRoot();
    try {
      writeFileSync(join(root, "a.md"), "a");
      const nothing = await beginDreamJournalRun({
        memoryRoot: root,
        trigger: "manual",
        now: at(0),
        readMemoryFile: reader,
      });
      await nothing.snapshotBeforeFirstTouch(join(root, "a.md"));
      await nothing.finalize({ status: "succeeded", now: at(1) });
      const failed = await beginDreamJournalRun({
        memoryRoot: root,
        trigger: "scheduled",
        now: at(10),
        readMemoryFile: reader,
      });
      await failed.snapshotBeforeFirstTouch(join(root, "a.md"));
      writeFileSync(join(root, "a.md"), "b");
      await failed.finalize({ status: "failed", reasonCode: "aborted", now: at(11) });
      out.push({ name: "nothing and failed", files: dump(root) });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  // 3. Skip rows, the cap of ten, and eviction before other runs.
  {
    const root = newRoot();
    try {
      for (let index = 0; index < 12; index += 1) {
        await recordDreamJournalSkip({
          memoryRoot: root,
          trigger: "manual",
          reasonCode: index % 2 === 0 ? "lock_held" : "no_new_turns",
          now: at(index * 1000),
        });
      }
      const listed = await listDreamJournalRuns({ memoryRoot: root });
      out.push({
        name: "skip rows",
        count: listed.length,
        files: dump(root).length,
        newestReason: listed[0]?.reasonCode,
        oldestStartedAt: listed.at(-1)?.startedAt,
      });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  // 4. The total cap of thirty: skip rows go first, then the oldest of the others.
  {
    const root = newRoot();
    try {
      for (let index = 0; index < 32; index += 1) {
        const handle = await beginDreamJournalRun({
          memoryRoot: root,
          trigger: "manual",
          now: at(index * 1000),
          readMemoryFile: reader,
        });
        await handle.finalize({ status: "succeeded", now: at(index * 1000 + 1) });
        if (index % 8 === 0)
          await recordDreamJournalSkip({
            memoryRoot: root,
            trigger: "manual",
            reasonCode: "lock_held",
            now: at(index * 1000 + 500),
          });
      }
      const listed = await listDreamJournalRuns({ memoryRoot: root, limit: 100 });
      out.push({
        name: "total cap",
        count: listed.length,
        skipped: listed.filter((run) => run.outcome === "skipped").length,
        oldest: listed.at(-1)?.startedAt,
        newest: listed[0]?.startedAt,
      });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  // 5. An interrupted run is settled by the next begin. The stored file is written by hand in Node's shape.
  {
    const root = newRoot();
    try {
      writeFileSync(join(root, "a.md"), "after crash");
      const directory = join(root, ".fork_dream-journal");
      mkdirSync(directory);
      const stale = {
        id: "stale-run",
        startedAt: at(-5000).toISOString(),
        trigger: "manual",
        outcome: "running",
        items: [{ id: "i1", file: "a.md", before: { content: "before crash" }, after: null }],
      };
      writeFileSync(join(directory, "stale-run.json"), JSON.stringify(stale));
      await beginDreamJournalRun({
        memoryRoot: root,
        trigger: "manual",
        now: at(0),
        readMemoryFile: reader,
      });
      out.push({ name: "interrupted run", stored: stale, files: dump(root) });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  // 6. A corrupt file is renamed aside and left out; the parse corpus decides what Node accepts.
  {
    const root = newRoot();
    try {
      const directory = join(root, ".fork_dream-journal");
      mkdirSync(directory);
      const valid = (id: string, extra: Record<string, unknown> = {}) => ({
        id,
        startedAt: at(0).toISOString(),
        trigger: "manual",
        outcome: "nothing",
        items: [],
        ...extra,
      });
      const corpus: { name: string; id: string; text: string }[] = [
        { name: "valid", id: "ok", text: JSON.stringify(valid("ok")) },
        {
          name: "valid with a finish time and a reason",
          id: "ok2",
          text: JSON.stringify(valid("ok2", { finishedAt: at(1).toISOString(), reasonCode: "x" })),
        },
        {
          name: "an id that differs from the file name",
          id: "wrong",
          text: JSON.stringify(valid("other")),
        },
        {
          name: "a start time that is not a date",
          id: "baddate",
          text: JSON.stringify(valid("baddate", { startedAt: "nope" })),
        },
        {
          name: "an unknown trigger",
          id: "badtrigger",
          text: JSON.stringify(valid("badtrigger", { trigger: "auto" })),
        },
        {
          name: "an unknown outcome",
          id: "badoutcome",
          text: JSON.stringify(valid("badoutcome", { outcome: "done" })),
        },
        {
          name: "items that are not a list",
          id: "baditems",
          text: JSON.stringify(valid("baditems", { items: {} })),
        },
        {
          name: "a reason that is not text",
          id: "badreason",
          text: JSON.stringify(valid("badreason", { reasonCode: 5 })),
        },
        {
          name: "a finish time that is not a date",
          id: "badfinish",
          text: JSON.stringify(valid("badfinish", { finishedAt: 5 })),
        },
        {
          name: "an item with an action",
          id: "item",
          text: JSON.stringify(
            valid("item", {
              items: [
                { id: "i", action: "created", file: "a.md", before: null, after: { content: "x" } },
              ],
            }),
          ),
        },
        {
          name: "an item with an unknown action",
          id: "itemaction",
          text: JSON.stringify(
            valid("itemaction", {
              items: [{ id: "i", action: "moved", file: "a.md", before: null, after: null }],
            }),
          ),
        },
        {
          name: "an item with an empty file name",
          id: "itemfile",
          text: JSON.stringify(
            valid("itemfile", { items: [{ id: "i", file: "", before: null, after: null }] }),
          ),
        },
        {
          name: "an item whose snapshot has no content",
          id: "itemsnap",
          text: JSON.stringify(
            valid("itemsnap", { items: [{ id: "i", file: "a.md", before: {}, after: null }] }),
          ),
        },
        {
          name: "an item without a before",
          id: "itembefore",
          text: JSON.stringify(
            valid("itembefore", { items: [{ id: "i", file: "a.md", after: null }] }),
          ),
        },
        {
          name: "an item id that is not text",
          id: "itemid",
          text: JSON.stringify(
            valid("itemid", { items: [{ id: 1, file: "a.md", before: null, after: null }] }),
          ),
        },
        { name: "not JSON", id: "garbage", text: "{nope" },
        { name: "a JSON array", id: "array", text: "[]" },
        {
          name: "an unknown extra key",
          id: "extra",
          text: JSON.stringify(valid("extra", { surprise: 1 })),
        },
      ];
      for (const entry of corpus) writeFileSync(join(directory, `${entry.id}.json`), entry.text);
      const listed = await listDreamJournalRuns({ memoryRoot: root, limit: 100 });
      const accepted = new Set(listed.map((run) => run.id));
      const remaining = readdirSync(directory).sort();
      out.push({
        name: "parse corpus",
        corpus: corpus.map((entry) => ({ ...entry, accepted: accepted.has(entry.id) })),
        renamed: remaining
          .filter((name) => name.includes(".corrupt-"))
          .map((name) => name.replace(/\.corrupt-[0-9a-f]{8}$/u, ".corrupt-$SUFFIX")),
      });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }
  return out;
}
