//! Fork: the resident pool (specs/fork-rust-session-resident-pool.md; Node `SessionResidentPool` in
//! `zcode-protocol/session-resident-pool.ts`). An open session holds its kernel actor and, through it, a per-session MCP
//! manager with its own stdio server processes. Desktop does not close a task when the user leaves it, so without this
//! pool every task the agent ever opened kept its processes until the agent exited.
//!
//! Rules: an unprotected session idle for [`IDLE_TIMEOUT`] is unloaded; above [`HIGH_WATER`] open sessions the least
//! recently used unprotected ones are unloaded down to [`TARGET`]. An unload is `session/lifecycle/stop`: the bridge
//! closes, the kernel actor ends, the App sees `unloaded`; the stored session stays and the next request opens it again.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::session_api::{Ack as KernelAck, Command, EndReason};
use rust_cli_protocol_core::sessions::Bridged;

use crate::commands::send;
use crate::live::Live;
use crate::server::Server;

/// Node `DEFAULT_SESSION_RESIDENT_IDLE_TIMEOUT_MS`.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Node `DEFAULT_SESSION_RESIDENT_HIGH_WATER_COUNT`.
pub(crate) const HIGH_WATER: usize = 16;
/// Node `DEFAULT_SESSION_RESIDENT_TARGET_COUNT` (the low water mark).
pub(crate) const TARGET: usize = 8;
/// Node's resource sampler runs every 60 s; here the sweep is the only trigger.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Ids of the release lease commands: the kernel ignores a command id it has seen.
static LEASES: AtomicU64 = AtomicU64::new(0);

/// The pool's one table, per open session: the instant its idle clock started (Node `eligibleSinceAt`, which a touch
/// resets and a protection clears; the first sweep that finds the session unprotected starts it again) and the instant
/// it was last used (Node `lastTouchedAt`, which only a touch moves). The timeout pass reads the idle clock, the high
/// water pass the last use.
#[derive(Default)]
pub(crate) struct ResidentPool {
    table: Mutex<Table>,
    /// One sweep at a time (Node's `rebalancing` flag).
    sweeping: AtomicBool,
}

#[derive(Default)]
struct Table {
    idle_since: HashMap<String, Instant>,
    last_used: HashMap<String, Instant>,
}

impl ResidentPool {
    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A request used these sessions (Node `acquireOperation` and its release both touch): the idle clock restarts and
    /// the last use moves to `now`.
    pub(crate) fn touch(&self, ids: &[String], now: Instant) {
        let mut guard = self.table();
        let table = &mut *guard;
        for id in ids {
            for instants in [&mut table.idle_since, &mut table.last_used] {
                let entry = instants.entry(id.clone()).or_insert(now);
                if *entry < now {
                    *entry = now;
                }
            }
        }
    }

    /// A protection fact holds: the idle clock stops, and starts again at the first sweep that finds none. The last use
    /// is kept.
    fn protect(&self, id: &str) {
        self.table().idle_since.remove(id);
    }

    /// The start of `id`'s idle clock and its last use, both started at `now` when it has none (a session never
    /// touched was last used when the pool first saw it).
    fn instants(&self, id: &str, now: Instant) -> (Instant, Instant) {
        let mut table = self.table();
        let since = *table.idle_since.entry(id.to_owned()).or_insert(now);
        let used = *table.last_used.entry(id.to_owned()).or_insert(now);
        (since, used)
    }

    /// The current start of `id`'s clock, if it has one (a touch may have moved it since a sweep read it).
    fn idle_since_now(&self, id: &str) -> Option<Instant> {
        self.table().idle_since.get(id).copied()
    }

    /// Drops the entries of sessions that are no longer open (closed by `session/close`, delete, lifecycle stop or an
    /// unload of this pool).
    fn prune(&self, open: &HashSet<String>) {
        let mut table = self.table();
        table.idle_since.retain(|id, _| open.contains(id));
        table.last_used.retain(|id, _| open.contains(id));
    }

    /// An unloaded session leaves the table; a later open starts fresh.
    fn forget(&self, id: &str) {
        let mut table = self.table();
        table.idle_since.remove(id);
        table.last_used.remove(id);
    }

    #[cfg(test)]
    pub(crate) fn tracked(&self) -> Vec<String> {
        let table = self.table();
        table
            .idle_since
            .keys()
            .chain(table.last_used.keys())
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    }
}

/// Starts the sweep task of the production handler. It holds the server weakly and ends with it.
pub(crate) fn start(server: &Arc<Server>, spawner: &rust_cli_base::Spawner) {
    let server: Weak<Server> = Arc::downgrade(server);
    drop(spawner.spawn_resident("resident-pool-sweep", async move {
        loop {
            tokio::time::sleep(SWEEP_INTERVAL).await;
            let Some(server) = server.upgrade() else {
                return;
            };
            sweep(&server, Instant::now()).await;
        }
    }));
}

/// Clears the sweep flag when the sweep ends, also when its future is dropped.
struct Sweeping<'a>(&'a AtomicBool);

impl Drop for Sweeping<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Why a session was unloaded (Node `SessionDeactivationReason`).
#[derive(Clone, Copy)]
enum Reason {
    IdleTimeout,
    HighWater,
}

impl Reason {
    fn wire(self) -> &'static str {
        match self {
            Self::IdleTimeout => "idle_timeout",
            Self::HighWater => "high_water_lru",
        }
    }
}

/// One pass of the pool at `now` (Node `rebalance`). Returns the sessions it unloaded, in order.
pub(crate) async fn sweep(server: &Server, now: Instant) -> Vec<String> {
    let pool = &server.resident;
    if pool.sweeping.swap(true, Ordering::AcqRel) {
        return Vec::new();
    }
    let _sweeping = Sweeping(&pool.sweeping);
    let open = server.bridge.sessions();
    let ids: Vec<String> = open
        .iter()
        .map(|bridged| bridged.handle.id().as_str().to_owned())
        .collect();
    pool.prune(&ids.iter().cloned().collect());

    let mut candidates = Vec::new();
    for (id, bridged) in ids.iter().zip(&open) {
        if protected(server, id, bridged).await {
            pool.protect(id);
            continue;
        }
        let (since, used) = pool.instants(id, now);
        candidates.push((since, used, id.clone(), bridged.clone()));
    }
    // Timeout pass: oldest idle clock first.
    candidates.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.2.cmp(&right.2)));

    let mut resident = open.len();
    let mut unloaded = Vec::new();
    let mut kept = Vec::new();
    for (since, used, id, bridged) in candidates {
        let idle = now.saturating_duration_since(since);
        if idle >= IDLE_TIMEOUT {
            if unload(
                server,
                &id,
                &bridged,
                Reason::IdleTimeout,
                resident,
                since,
                idle,
            )
            .await
            {
                resident -= 1;
                unloaded.push(id);
            }
        } else {
            kept.push((since, used, id, bridged));
        }
    }
    // Least recently used first (Node sorts by `lastUsedAt`), down to the target; protected sessions are not
    // candidates, so the count can stay above the high water mark.
    if resident > HIGH_WATER {
        kept.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.2.cmp(&right.2)));
        for (since, _used, id, bridged) in kept {
            if resident <= TARGET {
                break;
            }
            let idle = now.saturating_duration_since(since);
            if unload(
                server,
                &id,
                &bridged,
                Reason::HighWater,
                resident,
                since,
                idle,
            )
            .await
            {
                resident -= 1;
                unloaded.push(id);
            }
        }
    }
    unloaded
}

/// The protection facts that need no release lease (spec rule 3). The actor's own busy state is asked by the lease.
async fn protected(server: &Server, id: &str, bridged: &Arc<Bridged<Live>>) -> bool {
    if synchronously_protected(server, id, bridged) {
        return true;
    }
    if server.context.off_peak.has_active_run(id) {
        return true;
    }
    // A read that fails keeps the session: unloading is never worth a guess.
    let session = SessionId::new(id);
    if server
        .kernel
        .queries()
        .is_draft(&session)
        .await
        .unwrap_or(true)
    {
        return true;
    }
    bridged
        .handle
        .background_tasks()
        .await
        .map_or(true, |works| !works.is_empty())
}

/// The facts the protocol holds itself: checked again right before the close, while the unload gate holds requests.
fn synchronously_protected(server: &Server, id: &str, bridged: &Arc<Bridged<Live>>) -> bool {
    let ids = [id.to_owned()];
    bridged.sink.subscribed()
        || bridged.sink.preparing()
        || bridged.sink.residency_busy()
        || !crate::fork::session_deletion::busy_session_ids(server, &ids).is_empty()
}

/// Unloads one session the same way `session/lifecycle/stop` does, unless a fresh check finds it protected.
async fn unload(
    server: &Server,
    id: &str,
    bridged: &Arc<Bridged<Live>>,
    reason: Reason,
    resident_before: usize,
    since: Instant,
    idle: Duration,
) -> bool {
    // The unload gate is the one owner of "unloading": from here until it drops, a request or subscribe for the session
    // waits in `InFlight::admit` instead of reaching an actor that holds the release lease, and then opens the session
    // again. It is dropped after the lease is returned or the actor has ended.
    let Some(_unloading) = server.in_flight.begin_unload(id) else {
        server.resident.protect(id);
        return false;
    };
    let number = LEASES.fetch_add(1, Ordering::Relaxed);
    let lease = format!("resident-pool:{number}");
    let take = send(
        bridged.handle.as_ref(),
        &format!("{lease}:take"),
        Command::ReserveRelease {
            reserved: true,
            lease: lease.clone(),
        },
    )
    .await;
    if !matches!(take, KernelAck::Accepted { .. }) {
        tracing::debug!(event = "protocol.session.resident_kept", session = %id, gate = "lease_refused");
        server.resident.protect(id);
        return false;
    }
    // With the lease held the actor starts nothing and the gate admits no request, so after the async reads nothing can
    // change the facts below before the close. A request that ended after the sweep read the clock restarted it.
    let session = SessionId::new(id);
    let closed = !protected(server, id, bridged).await
        && server.resident.idle_since_now(id) == Some(since)
        && !synchronously_protected(server, id, bridged);
    if closed {
        server.bridge.close(&session);
    }
    if !closed {
        tracing::debug!(event = "protocol.session.resident_kept", session = %id, gate = "protected_under_lease");
        let returned = send(
            bridged.handle.as_ref(),
            &format!("{lease}:return"),
            Command::ReserveRelease {
                reserved: false,
                lease,
            },
        )
        .await;
        if !matches!(returned, KernelAck::Accepted { .. }) {
            // A lease that is not returned leaves the actor refusing every command until it ends.
            tracing::warn!(event = "protocol.session.resident_lease_return_failed", session = %id);
        }
        // A reset clock is kept; any other reason is a protection fact.
        if server.resident.idle_since_now(id) == Some(since) {
            server.resident.protect(id);
        }
        return false;
    }
    server.resident.forget(id);
    server.stop_workflow_reminders(&session);
    bridged.handle.close(EndReason::Other).await;
    server.announce_lifecycle(&session, "unloaded").await;
    tracing::info!(
        event = "protocol.session.resident_unloaded",
        session = %id,
        reason = reason.wire(),
        resident_before,
        idle_ms = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX),
        idle_timeout_ms = u64::try_from(IDLE_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
        high_water = HIGH_WATER,
        target = TARGET,
        "idle session unloaded"
    );
    true
}

#[cfg(test)]
#[path = "resident_pool_tests.rs"]
mod tests;
