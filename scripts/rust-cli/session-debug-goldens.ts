#!/usr/bin/env -S pnpm exec tsx
/**
 * Node side of the session/debug goldens (specs/fork-rust-session-debug.md).
 *
 * Drives Node's own code, no copy of it:
 * - `observeSessionDebug` and `readSessionDebug` for a main session record;
 * - `observeDetachedChildSessionDebug` and `readDetachedChildSessionDebug` for subagent children (the FIFO of 16);
 * - `sessionDebugSnapshotSchema` (strict) validates every snapshot Node produces.
 *
 * A scenario is a list of completed model requests in the neutral shape Rust has (`ModelCall`): ids, times, usage
 * without the cache folded in. This script turns each one into the `ModelNetworkStatus` event Node would see for the same
 * request (what Rust cannot know is left out of the payload: headers, status code, base URL, max attempts), and records
 * the snapshot Node builds. Rust replays the same requests and must produce the same snapshot
 * (packages/rust-cli/crates/protocol-zcode/src/session_debug_tests.rs).
 *
 * It writes packages/rust-cli/crates/protocol-zcode/tests/golden/session-debug.json.
 *
 * Run from the repository root. Node's bootstrap module needs no build:
 *   TSX_TSCONFIG_PATH=$PWD/scripts/rust-cli/tsconfig.nested-goldens.json \
 *     pnpm exec tsx scripts/rust-cli/session-debug-goldens.ts
 * (if a fresh checkout cannot resolve a workspace package, build once: pnpm --filter "@zcode/core^..." build)
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { SessionEventType, type SessionEvent } from "@zcode/contracts";
import { sessionDebugSnapshotSchema } from "../../packages/shared/src/session-debug.ts";
import {
  observeDetachedChildSessionDebug,
  observeSessionDebug,
  readDetachedChildSessionDebug,
  readSessionDebug,
} from "../../apps/zcode-cli/packages/bootstrap/src/zcode-protocol/session-debug.ts";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "../..");
const out = join(root, "packages/rust-cli/crates/protocol-zcode/tests/golden");
mkdirSync(out, { recursive: true });

interface Call {
  requestId: string;
  /** The Rust query source: `main_turn` (main thread), `subagent`, `compact` or `session_title` (a side request). */
  source: "main_turn" | "subagent" | "compact" | "session_title";
  startedAtMs: number;
  firstContentAtMs: number | null;
  completedAtMs: number;
  retries: number;
  /** Rust's usage: `input` excludes the cache. */
  usage: { input: number; output: number; cacheRead: number; cacheWrite: number } | null;
  providerId: string;
  modelId: string;
  traceId: string;
  queryId: string | null;
}

/** A retry or stall notice of the request in flight (Rust's `ModelNotice::Retrying` and `ModelNotice::Stalled`). */
interface NoticeStep {
  notice: "retrying" | "stalled";
  traceId: string;
  queryId: string | null;
  providerId: string;
  modelId: string;
  atMs: number;
  /** retrying: the failed attempt, the wait before the next one, and the error text. */
  attempt?: number;
  /** retrying: Rust's `max_retries`, the retries after the first attempt; Node's `maxAttempts` is that plus one. */
  maxRetries?: number;
  delayMs?: number;
  message?: string;
}
type Step = Call | NoticeStep;

// The test session of the Rust replay selects `fixture/scripted` and its clock reads 5 ms.
const notice = (overrides: Partial<NoticeStep> & Pick<NoticeStep, "notice">): NoticeStep => ({
  traceId: "turn_1",
  queryId: "command_1",
  providerId: "fixture",
  modelId: "scripted",
  atMs: 5,
  maxRetries: 5,
  ...overrides,
});

const call = (requestId: string, overrides: Partial<Call> = {}): Call => ({
  requestId,
  source: "main_turn",
  startedAtMs: 1_000,
  firstContentAtMs: 3_000,
  completedAtMs: 6_000,
  retries: 0,
  usage: { input: 200, output: 120, cacheRead: 800, cacheWrite: 0 },
  providerId: "provider",
  modelId: "model",
  traceId: "turn_1",
  queryId: "command_1",
  ...overrides,
});

/**
 * The event Node sees for `item`. The query source is the one Node's runtime stamps: a subagent child's own requests
 * carry `subagent` (`querySourceForTask`, core `runtime/methods/turn-model-step-usage.ts`), so Node's child record has
 * entries and no rounds.
 */
function eventOf(sessionId: string, item: Step, noticeId: string, child: boolean): SessionEvent {
  if ("notice" in item) {
    return {
      id: noticeId,
      sessionId,
      traceId: item.traceId,
      turnId: "turn",
      sequenceNumber: 1,
      timestamp: new Date(item.atMs),
      type: SessionEventType.ModelNetworkStatus,
      payload: {
        type: item.notice === "retrying" ? "model_retry_scheduled" : "model_stream_stalled",
        querySource: child ? "subagent" : "main_turn",
        ...(item.queryId ? { queryId: item.queryId } : {}),
        providerId: item.providerId,
        modelId: item.modelId,
        timestamp: new Date(item.atMs).toISOString(),
        ...(item.notice === "retrying"
          ? {
              attempt: item.attempt,
              nextAttempt: (item.attempt ?? 0) + 1,
              maxAttempts: (item.maxRetries ?? 0) + 1,
              delayMs: item.delayMs,
              message: item.message,
            }
          : {}),
        requestHeaders: {},
        responseHeaders: {},
      },
    } as SessionEvent;
  }
  const querySource = item.source;
  return {
    id: item.requestId,
    sessionId,
    traceId: item.traceId,
    turnId: "turn",
    sequenceNumber: 1,
    timestamp: new Date(item.completedAtMs),
    type: SessionEventType.ModelNetworkStatus,
    payload: {
      type: "model_request_completed",
      requestId: item.requestId,
      querySource,
      ...(item.queryId ? { queryId: item.queryId } : {}),
      providerId: item.providerId,
      modelId: item.modelId,
      attempt: item.retries + 1,
      timestamp: new Date(item.completedAtMs).toISOString(),
      durationMs: item.completedAtMs - item.startedAtMs,
      ...(item.firstContentAtMs === null
        ? {}
        : { timeToFirstContentMs: Math.max(0, item.firstContentAtMs - item.startedAtMs) }),
      ...(item.usage
        ? {
            usage: {
              inputTokens: item.usage.input + item.usage.cacheWrite + item.usage.cacheRead,
              outputTokens: item.usage.output,
              cacheReadTokens: item.usage.cacheRead,
              cacheWriteTokens: item.usage.cacheWrite,
            },
          }
        : {}),
      requestHeaders: {},
      responseHeaders: {},
    },
  } as SessionEvent;
}

const plain = (value: unknown): unknown => JSON.parse(JSON.stringify(value));

interface Main {
  name: string;
  calls: Step[];
}
interface Children {
  name: string;
  children: { sessionId: string; calls: Step[] }[];
}

const mains: Main[] = [
  {
    name: "one main request (the DBG01 timing: first output at 2 s, end at 5 s, 120 tokens)",
    calls: [
      call("req_1", { startedAtMs: 10_000, firstContentAtMs: 12_000, completedAtMs: 15_000 }),
    ],
  },
  {
    name: "the same request twice is recorded once",
    calls: [call("req_1"), call("req_1"), call("req_2")],
  },
  {
    name: "a title and a compaction have entries and no round",
    calls: [
      call("req_1"),
      call("req_title", { source: "session_title", queryId: null }),
      call("req_compact", { source: "compact", queryId: null }),
      call("req_2"),
    ],
  },
  {
    name: "a request without usage makes the cache hit rate unknown for good",
    calls: [call("req_1"), call("req_2", { usage: null }), call("req_3")],
  },
  {
    name: "no first content, first content at the end, and first content after the end",
    calls: [
      call("req_none", { firstContentAtMs: null }),
      call("req_end", { firstContentAtMs: 6_000 }),
      call("req_late", { firstContentAtMs: 9_000 }),
      call("req_start", { firstContentAtMs: 1_000 }),
    ],
  },
  {
    name: "zero input and cache write",
    calls: [
      call("req_zero", { usage: { input: 0, output: 50, cacheRead: 0, cacheWrite: 0 } }),
      call("req_write", { usage: { input: 10, output: 5, cacheRead: 0, cacheWrite: 90 } }),
    ],
  },
  {
    name: "a retried request and a fractional timestamp",
    calls: [
      call("req_retry", {
        retries: 2,
        completedAtMs: 1_700_000_000_123,
        startedAtMs: 1_699_999_990_000,
        firstContentAtMs: 1_699_999_992_500,
      }),
    ],
  },
  {
    name: "a model that changes between requests",
    calls: [
      call("req_1"),
      call("req_2", {
        providerId: "other-provider",
        modelId: "other-model",
        traceId: "turn_2",
        queryId: "command_2",
      }),
    ],
  },
  {
    name: "retry and stall notices between requests are entries with the request's identity",
    calls: [
      call("req_1"),
      notice({
        notice: "retrying",
        attempt: 1,
        delayMs: 2_000,
        message: "rate limited: slow down",
      }),
      notice({ notice: "stalled" }),
      notice({
        notice: "retrying",
        attempt: 2,
        delayMs: 4_000,
        message: `network error: ${"x".repeat(2_100)}`,
        traceId: "turn_2",
        queryId: "command_2",
      }),
      call("req_2", { traceId: "turn_2", queryId: "command_2" }),
    ],
  },
  {
    name: "205 main requests trim to 200 rounds and 100 entries",
    calls: Array.from({ length: 205 }, (_, index) =>
      call(`req_${index + 1}`, {
        completedAtMs: 6_000 + index,
        usage: {
          input: 100 + index,
          output: 10 + (index % 7),
          cacheRead: index % 50,
          cacheWrite: index % 3,
        },
      }),
    ),
  },
];

const children: Children[] = [
  {
    name: "a child's requests are entries and make no round (their query source is subagent)",
    children: [
      {
        sessionId: "child_basic",
        calls: [
          call("child_req_1", { source: "subagent", queryId: null, traceId: "turn_c" }),
          call("child_compact", { source: "compact", queryId: null, traceId: "turn_c" }),
          call("child_req_1", { source: "subagent", queryId: null, traceId: "turn_c" }),
          call("child_req_2", {
            source: "subagent",
            queryId: null,
            traceId: "turn_c",
            usage: null,
          }),
        ],
      },
    ],
  },
  {
    name: "a child's retry and stall notices are entries",
    children: [
      {
        sessionId: "child_notices",
        calls: [
          notice({
            notice: "retrying",
            attempt: 1,
            delayMs: 1_000,
            message: "server error 503: overloaded",
            traceId: "turn_c",
            queryId: null,
            providerId: "child-provider",
            modelId: "child-model",
          }),
          notice({
            notice: "stalled",
            traceId: "turn_c",
            queryId: null,
            providerId: "child-provider",
            modelId: "child-model",
          }),
          call("child_notice_req", { source: "subagent", queryId: null, traceId: "turn_c" }),
        ],
      },
    ],
  },
  {
    name: "a 17th new child evicts the oldest; an observed child keeps its place",
    children: [
      ...Array.from({ length: 17 }, (_, index) => ({
        sessionId: `child_fifo_${index + 1}`,
        calls: [call(`fifo_req_${index + 1}`, { source: "subagent", queryId: null })],
      })),
      // Observed again: it stays second in line, so the 18th child evicts it.
      {
        sessionId: "child_fifo_2",
        calls: [call("fifo_req_2_again", { source: "subagent", queryId: null })],
      },
      {
        sessionId: "child_fifo_18",
        calls: [call("fifo_req_18", { source: "subagent", queryId: null })],
      },
    ],
  },
];

const mainResults = mains.map((scenario) => {
  const sessionId = "session_main";
  const record = { app: { sessionId } };
  let notices = 0;
  for (const item of scenario.calls)
    observeSessionDebug(
      record,
      eventOf(sessionId, item, "notice" in item ? `notice-${++notices}` : "", false),
    );
  return {
    name: scenario.name,
    sessionId,
    calls: scenario.calls,
    snapshot: sessionDebugSnapshotSchema.parse(plain(readSessionDebug(record))),
  };
});

const childResults = children.map((scenario) => {
  // Rust numbers a record's notices from 1, per record.
  const counts = new Map<string, number>();
  const nextNotice = (id: string): number => {
    counts.set(id, (counts.get(id) ?? 0) + 1);
    return counts.get(id)!;
  };
  for (const child of scenario.children)
    for (const item of child.calls)
      observeDetachedChildSessionDebug(
        child.sessionId,
        eventOf(
          child.sessionId,
          item,
          "notice" in item ? `notice-${nextNotice(child.sessionId)}` : "",
          true,
        ),
      );
  return {
    name: scenario.name,
    children: scenario.children.map((child) => {
      const snapshot = readDetachedChildSessionDebug(child.sessionId);
      return {
        sessionId: child.sessionId,
        calls: child.calls,
        snapshot: snapshot ? sessionDebugSnapshotSchema.parse(plain(snapshot)) : null,
      };
    }),
  };
});

writeFileSync(
  join(out, "session-debug.json"),
  `${JSON.stringify({ main: mainResults, children: childResults }, null, 2)}\n`,
);
console.log(`wrote ${mainResults.length} main and ${childResults.length} child scenarios`);
