// The lock marker section of the Dream goldens: Node's real dream-lock.ts run over temporary directories. Process ids are
// symbolic in the output ($SELF, $PARENT, $DEAD) so the Rust tests substitute their own.
import { spawnSync } from "node:child_process";
import {
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  acquireDreamLock,
  restoreDreamLockAfterFailure,
  writeDreamConsolidatedAt,
} from "../../apps/zcode-cli/packages/core/src/memory/dream-lock.ts";

const NOW = Date.UTC(2026, 10, 29, 12, 0, 0);
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

function deadPid(): number {
  const child = spawnSync(process.execPath, ["-e", ""]);
  if (child.pid === undefined) throw new Error("no pid for the dead process");
  return child.pid;
}

const symbols = (): Record<string, string> => ({
  $SELF: String(process.pid),
  $PARENT: String(process.ppid),
  $DEAD: String(deadPid()),
});

function expand(template: string, table: Record<string, string>): string {
  return Object.entries(table).reduce((text, [name, pid]) => text.split(name).join(pid), template);
}

/** The marker text with this run's pids and tokens replaced by the symbols, so it is comparable across runs. */
function normalize(raw: string, table: Record<string, string>): string {
  let text = raw.replace(/"token":"[^"]*"/u, '"token":"$TOKEN"');
  for (const [name, pid] of Object.entries(table))
    text = text.split(`"pid":${pid}`).join(`"pid":${name}`);
  return text;
}

interface MarkerCase {
  name: string;
  /** null: no file. `raw` may use $SELF, $PARENT and $DEAD. */
  marker: { raw: string; ageMs: number } | null;
}

const markerCases: MarkerCase[] = [
  { name: "no marker", marker: null },
  {
    name: "fresh running marker of a live pid",
    marker: { raw: '{"pid":$PARENT,"token":"t","status":"running"}', ageMs: MINUTE },
  },
  {
    name: "fresh running marker of this pid",
    marker: { raw: '{"pid":$SELF,"token":"t","status":"running"}', ageMs: MINUTE },
  },
  {
    name: "running marker of a live pid older than seven days",
    marker: { raw: '{"pid":$PARENT,"token":"t","status":"running"}', ageMs: 8 * DAY },
  },
  {
    name: "running marker just under seven days",
    marker: { raw: '{"pid":$PARENT,"token":"t","status":"running"}', ageMs: 7 * DAY - MINUTE },
  },
  {
    name: "running marker of a dead pid",
    marker: { raw: '{"pid":$DEAD,"token":"t","status":"running"}', ageMs: MINUTE },
  },
  {
    name: "running marker with pid 1",
    marker: { raw: '{"pid":1,"token":"t","status":"running"}', ageMs: MINUTE },
  },
  {
    name: "marker without a status and a live pid",
    marker: { raw: '{"pid":$PARENT,"token":"t"}', ageMs: MINUTE },
  },
  {
    name: "succeeded marker younger than an hour",
    marker: { raw: '{"pid":$SELF,"token":"t","status":"succeeded"}', ageMs: 30 * MINUTE },
  },
  {
    name: "succeeded marker just under an hour",
    marker: { raw: '{"pid":$SELF,"token":"t","status":"succeeded"}', ageMs: HOUR - 1 },
  },
  {
    name: "succeeded marker exactly an hour old",
    marker: { raw: '{"pid":$SELF,"token":"t","status":"succeeded"}', ageMs: HOUR },
  },
  {
    name: "succeeded marker older than an hour",
    marker: { raw: '{"pid":$SELF,"token":"t","status":"succeeded"}', ageMs: 2 * HOUR },
  },
  { name: "legacy number of a live pid", marker: { raw: "$PARENT", ageMs: MINUTE } },
  {
    name: "legacy number of a live pid older than seven days",
    marker: { raw: "$PARENT", ageMs: 8 * DAY },
  },
  { name: "legacy number of a dead pid", marker: { raw: "$DEAD", ageMs: MINUTE } },
  { name: "legacy number with a newline", marker: { raw: "$PARENT\n", ageMs: MINUTE } },
  { name: "the restored form 0, fresh", marker: { raw: "0", ageMs: MINUTE } },
  { name: "empty file, fresh", marker: { raw: "", ageMs: MINUTE } },
  { name: "empty file, older than an hour", marker: { raw: "", ageMs: 2 * HOUR } },
  { name: "garbage, fresh", marker: { raw: "abc", ageMs: MINUTE } },
  { name: "garbage, older than an hour", marker: { raw: "abc", ageMs: 2 * HOUR } },
  { name: "an empty object, fresh", marker: { raw: "{}", ageMs: MINUTE } },
  { name: "a JSON string, fresh", marker: { raw: '"x"', ageMs: MINUTE } },
  { name: "JSON null, fresh", marker: { raw: "null", ageMs: MINUTE } },
  {
    name: "a pid that is not an integer",
    marker: { raw: '{"pid":1.5,"status":"running"}', ageMs: MINUTE },
  },
  {
    name: "a running marker without a pid, fresh",
    marker: { raw: '{"status":"running"}', ageMs: MINUTE },
  },
  {
    name: "a running marker without a pid, older than an hour",
    marker: { raw: '{"status":"running"}', ageMs: 2 * HOUR },
  },
];

function newRoot(): string {
  return mkdtempSync(join(tmpdir(), "zcode-dream-golden-"));
}

function setMarker(
  root: string,
  marker: MarkerCase["marker"],
  table: Record<string, string>,
): void {
  if (!marker) return;
  const path = join(root, ".consolidate-lock");
  writeFileSync(path, expand(marker.raw, table));
  const at = (NOW - marker.ageMs) / 1000;
  utimesSync(path, at, at);
}

export async function lockScenarios(): Promise<unknown[]> {
  const table = symbols();
  const out: unknown[] = [];
  for (const entry of markerCases) {
    const root = newRoot();
    try {
      setMarker(root, entry.marker, table);
      const lease = await acquireDreamLock({ memoryRoot: root, nowMs: NOW });
      const path = join(root, ".consolidate-lock");
      const after = lease ? readFileSync(path, "utf8") : null;
      const result: Record<string, unknown> = {
        name: entry.name,
        marker: entry.marker,
        granted: lease !== null,
        priorKept: lease?.prior ? true : false,
      };
      if (lease) {
        result.markerAfter = normalize(after!, table);
        result.mtimeAfterMs = statSync(path).mtimeMs;
        result.mode = (statSync(path).mode & 0o777).toString(8);
        // Success: the marker becomes succeeded with the lease's mtime, and `.consolidated-at` appears.
        const second = newRoot();
        try {
          setMarker(second, entry.marker, table);
          const secondLease = (await acquireDreamLock({ memoryRoot: second, nowMs: NOW }))!;
          await writeDreamConsolidatedAt(second, secondLease);
          result.successMarker = normalize(
            readFileSync(join(second, ".consolidate-lock"), "utf8"),
            table,
          );
          result.successMtimeMs = statSync(join(second, ".consolidate-lock")).mtimeMs;
          result.consolidatedAt = readFileSync(join(second, ".consolidated-at"), "utf8");
        } finally {
          rmSync(second, { recursive: true, force: true });
        }
        // Failure: a first lock is removed, a prior one is rewritten as 0 with its old mtime.
        const third = newRoot();
        try {
          setMarker(third, entry.marker, table);
          const thirdLease = (await acquireDreamLock({ memoryRoot: third, nowMs: NOW }))!;
          await restoreDreamLockAfterFailure({ memoryRoot: third, lease: thirdLease });
          const restored = join(third, ".consolidate-lock");
          try {
            result.restoredMarker = readFileSync(restored, "utf8");
            result.restoredMtimeMs = statSync(restored).mtimeMs;
          } catch {
            result.restoredMarker = null;
          }
        } finally {
          rmSync(third, { recursive: true, force: true });
        }
      }
      out.push(result);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }
  // A stale owner cannot restore or complete over a replacement lease.
  const root = newRoot();
  try {
    const first = (await acquireDreamLock({ memoryRoot: root, nowMs: NOW }))!;
    const path = join(root, ".consolidate-lock");
    writeFileSync(path, '{"pid":1,"token":"replacement","status":"running"}');
    await restoreDreamLockAfterFailure({ memoryRoot: root, lease: first });
    const afterRestore = readFileSync(path, "utf8");
    let completion: string;
    try {
      await writeDreamConsolidatedAt(root, first);
      completion = "completed";
    } catch (error) {
      completion = (error as Error).message;
    }
    out.push({
      name: "a stale owner",
      restoreLeftReplacement: afterRestore === '{"pid":1,"token":"replacement","status":"running"}',
      completion,
      consolidatedAtExists: readdirSync(root).includes(".consolidated-at"),
    });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
  return out;
}
