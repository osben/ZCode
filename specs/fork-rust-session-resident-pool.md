# Rust session resident pool (idle unload)

Status: implemented on `fix/rust-mcp-session-leak`.

Decision: the user approved porting Node's idle unload to zcode-rs on 2026-12-03 ("option A"), after the
measurement in the background below.

## Background

On fork.11 (ZCode Preview RS) the `zcode-rs app-server --stdio --surface desktop` process had 17 children
`node ~/.hindsight/coding-agents/dist/mcp-server.js` after about 16 tasks (82 MB each, about 1.4 GB). The Node
runtime in the same setup kept 4.

Cause: zcode-rs keeps every session it opened until the process exits. Each open session forks its own MCP manager
(`specs/fork-rust-mcp-isolation.md`, default isolation `session`), and that manager shuts down only when the
session's kernel actor ends. Desktop does not close a task when the user switches away from it, so the count grows by
one per task.

Node unloads idle sessions through its resident pool (`docs/session-idle-deactivation.md`,
`apps/zcode-cli/packages/bootstrap/src/zcode-protocol/session-resident-pool.ts`). An unload disposes the session app
and releases its MCP pool lease, so the session-isolated stdio servers exit.

## Product rules (Node's contract)

1. A session that is safe to unload and has been idle for 10 minutes is unloaded, however many sessions are open.
2. When more than 16 sessions are open, idle ones are unloaded at once, least recently used first, until 8 remain or
   no candidate is left. This does not wait for the 10 minutes. "Least recently used" is the last request that
   carried the session (Node `lastUsedAt`), not the idle clock: a protection stops the idle clock but keeps the last
   use, so sessions whose clocks restart together still go in the order they were used.
3. A protected session is never unloaded, even above 16. Protection, in Rust terms:
   - a turn runs, an interaction waits for an answer, inputs are queued (`Live::residency_busy`), or the actor itself
     refuses the release lease (`Command::ReserveRelease`: turn, compaction, job, queued or lane input, pending
     interaction);
   - a running subagent in the session (`running_session_ids`), a background command or agent
     (`SessionHandle::background_tasks`), a live workflow run (`Kernel::live_run_sessions`), or an off-peak run that
     is not terminal or still holds admitted input (`OffPeakRuns::has_active_run`);
   - a first submission is preparing (`Live::preparing`);
   - a conversation subscriber is attached (Desktop or mobile, `Live::subscribed`);
   - a protocol request or create for the session is in flight (`InFlight::busy`);
   - the store still holds the session as a draft (`StoreQueries::is_draft`), since a draft has no row to resume.
4. The 10 minutes start when the last protection fact is gone: a sweep that finds the session protected stops its
   clock, and the first sweep that finds it unprotected starts it again. Any request that carries the session id
   restarts the clock when it starts and when it ends.
5. An unload is the same as `session/lifecycle/stop`: the bridge stops forwarding, the workflow reminder clock stops,
   the kernel actor ends (which releases the session's MCP manager and its other per-session state), and the App gets
   `session/lifecycle/changed` with `unloaded`. The stored session and the task index are not touched, and no
   `session.removed` is sent.
6. A later subscribe, rows read or command opens the session again through the existing cold open.

## Owner and event order

One owner: `ResidentPool` in `protocol-zcode` (`fork/resident_pool.rs`), held by the `Server`. It keeps two instants
per open session: when its idle clock started (Node `eligibleSinceAt`: a touch resets it, a protection clears it) and
when it was last used (Node `lastTouchedAt`: only a touch moves it). Both start at the first sweep that sees a session
never touched. An unload or a close drops both. The production handler (`lib.rs::handler`) starts one resident
sweep task that runs every minute. Tests call `sweep(now)` directly.

```
request with sessionId -> InFlight::admit (waits while the session is unloading) -> pool.touch(id)
                       -> dispatch -> pool.touch(id)

sweep(now):
  open = bridge.sessions(); drop table entries of sessions no longer open
  for each: protected?  yes -> stop clock     no -> candidate(idle_since, started at now if none)
  timeout pass: candidates with now - idle_since >= 10 min, oldest idle clock first
  high water pass (open > 16): remaining candidates, oldest last use first, until 8 are open
  for each one:
    InFlight::begin_unload   request in flight or another unload -> stop clock, skip
    ReserveRelease(take)     refused -> stop clock, skip
    recheck the async protection facts
    idle_since still the value this sweep read?   no (a request reset it) -> keep the new clock, skip
    recheck subscriber, preparing, busy, in-flight
                          any -> ReserveRelease(return), skip
    bridge.close -> drop entry -> stop reminders -> handle.close(Other) -> announce unloaded
    drop the unload gate: waiting requests run and open the session again
```

The unload gate in `InFlight` is the one owner of "this session is unloading". From `begin_unload` until the
guard drops, a request or subscribe for the session waits in `admit` and never reaches the actor while it holds the
release lease (the actor would reject it with `session.releasing`). The guard drops after the lease is returned or
the actor has ended. A waiting request then dispatches as usual: against the open session if the unload was skipped,
or through a cold open if it was not. Requests for other sessions do not wait.

The release lease makes the check and the unload atomic for the actor: while the lease is held the actor starts no
turn, exactly as `session/releaseUnderDirectory` relies on. Since the gate admits no request, the clock and the
protocol facts cannot change between the last check and the close.

A sweep cancelled while it holds a lease (only at agent shutdown) leaves the lease held; the actor ends with the
process. The gate is released on drop, so waiting requests are not stuck.

## Differences from Node (accepted)

- The clock is checked once a minute, so an unload can come up to a minute after the 10 minutes.
- Node also protects detached sidecars (title generation, memory extraction, notification ledger). In Rust these run
  inside the actor or the kernel and are covered by the release lease where they hold the actor; a sidecar that does
  not is not tracked.
- Node skips a rebalance while any operation runs anywhere; Rust checks in-flight requests per session only.
- Cron jobs need no protection on Desktop: the Host schedules them and opens the session when one fires.
- The process group's MCP servers (TUI, `-p`, sessions without a workspace) are not per session and are unaffected.

## Acceptance (`protocol-zcode/src/fork/resident_pool_tests.rs`)

- A session idle for 10 minutes is unloaded: its actor ends and it leaves the bridge; one idle for 9 is kept.
- A request that carries the session restarts its clock.
- Each protection fact keeps the session: running turn, lease refused, background task, live workflow run,
  subscriber, draft, in-flight request. The clock restarts, so the session needs 10 more idle minutes after it frees.
- Idle timeouts run before the high water mark.
- A command that arrives while the pool holds the release lease waits for the unload, never reaches the leased
  actor, and opens the session again.
- A request that resets a candidate's clock while the sweep runs keeps that session.
- After a protection ends for many sessions at once, the high water pass still unloads them in last use order.
- An unload never starts while a request for the session runs, and holds only that session's new requests.
- With 17 idle sessions open the oldest 9 are unloaded at once, leaving 8; protected sessions are not counted as
  candidates, so 18 protected sessions stay 18.
- A session unloaded by the pool opens again on the next request.
- The close fix of `specs/fork-rust-mcp-isolation.md` (a closing `session/close` ends the actor).
- Live: the running app keeps at most one hindsight child per resident session, and the count drops after the idle
  window.
