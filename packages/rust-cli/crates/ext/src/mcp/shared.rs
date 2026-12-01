//! Fork (`specs/fork-rust-mcp-isolation.md`): the MCP connections that sessions of one workspace share.
//!
//! Node's pool keys a connection by server name, config and, for `isolation: "workspace"`, the workspace key; a
//! session-isolated connection is keyed by its own lease. Here every session owns an [`super::McpManager`], and a
//! server that declares workspace isolation opens its connection through this table instead of directly: the first
//! session spawns it, later sessions of the same workspace join it. Each session gets its own handle (a
//! [`super::rpc::Client`] with a [`Lease`]) and its own notice queue, so every manager keeps its generations,
//! reconnects and tool snapshots to itself.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rust_cli_base::Spawner;
use rust_cli_base::sync::LockUnpoisoned;
use serde_json::Value;

use super::connection::{ConnectFailure, Session};
use super::notices::{self, NoticeSender};
use super::rpc::{Client, Notice};

/// Workspace key, server name, fingerprint of the connection-relevant config.
pub(crate) type Key = (String, String, String);

struct Entry {
    /// Bumped whenever an opener finishes: a second session waits for the first one's handshake and joins it.
    settled: tokio::sync::watch::Sender<u64>,
    state: Mutex<State>,
}

impl Default for Entry {
    fn default() -> Self {
        Self {
            settled: tokio::sync::watch::channel(0).0,
            state: Mutex::default(),
        }
    }
}

/// Marks the key as being opened; dropping it (finished or cancelled) wakes the waiters.
struct Opening(Arc<Entry>);

impl Drop for Opening {
    fn drop(&mut self) {
        self.0.state.lock_unpoisoned().opening = false;
        self.0.settled.send_modify(|version| *version += 1);
    }
}

#[derive(Default)]
struct State {
    opening: bool,
    live: Option<Live>,
    /// Counts the connections this key has opened, so a lease of a closed one cannot touch the next.
    generation: u64,
}

struct Live {
    generation: u64,
    /// The connection itself; the hub closes it when the last lease goes.
    base: Arc<Client>,
    capabilities: Value,
    instructions: Option<String>,
    subscribers: Vec<(u64, NoticeSender)>,
    next_subscriber: u64,
    /// The sessions that hold a wire-level `resources/subscribe` of each uri. The server has one subscription per
    /// connection, so it is asked once and unsubscribed when the last holder leaves.
    wire: std::collections::HashMap<String, std::collections::BTreeSet<u64>>,
    /// The uris whose `resources/unsubscribe` is on its way. A session that subscribes such a uri waits for it to
    /// finish (the sender is dropped then), so the late unsubscribe cannot cancel the new subscription.
    unsubscribing: std::collections::HashMap<String, tokio::sync::watch::Sender<()>>,
}

pub(crate) struct SharedConnections {
    spawner: Spawner,
    entries: Mutex<HashMap<Key, Arc<Entry>>>,
}

/// One session's claim on a shared connection. Releasing it (or dropping it) leaves the connection; the last release
/// closes the connection.
pub(crate) struct Lease {
    entry: Arc<Entry>,
    spawner: Spawner,
    generation: u64,
    subscriber: u64,
    released: AtomicBool,
}

impl Lease {
    pub(crate) fn release(&self) {
        if self.released.swap(true, Ordering::AcqRel) {
            return;
        }
        // The spawns happen after the lock is released: a spawner that is already closed drops the task at once, and
        // dropping an `UnsubscribeMarker` takes this lock.
        let mut unsubscribes = Vec::new();
        let base = {
            let mut state = self.entry.state.lock_unpoisoned();
            let Some(live) = state
                .live
                .as_mut()
                .filter(|live| live.generation == self.generation)
            else {
                return;
            };
            live.subscribers.retain(|(id, _)| *id != self.subscriber);
            // The uris this session was the only holder of: the server keeps sending them to a connection that others
            // still use, so they are unsubscribed on it.
            let abandoned: Vec<String> = live
                .wire
                .iter_mut()
                .filter_map(|(uri, holders)| {
                    (holders.remove(&self.subscriber) && holders.is_empty()).then(|| uri.clone())
                })
                .collect();
            if live.subscribers.is_empty() {
                state.live.take().map(|live| live.base)
            } else {
                for uri in abandoned {
                    if begin_unsubscribe(live, &uri) {
                        let marker = self.marker(&uri);
                        unsubscribes.push((live.base.clone(), uri, marker));
                    }
                }
                None
            }
        };
        for (base, uri, marker) in unsubscribes {
            self.spawner
                .spawn_resident("mcp-shared-unsubscribe", async move {
                    let never = tokio_util::sync::CancellationToken::new();
                    let timeout = std::time::Duration::from_secs(30);
                    if let Err(error) = base
                        .request(
                            "resources/unsubscribe",
                            serde_json::json!({"uri": uri}),
                            timeout,
                            &never,
                        )
                        .await
                    {
                        tracing::warn!(%uri, %error, "MCP resource unsubscribe failed");
                    }
                    drop(marker);
                });
        }
        if let Some(base) = base {
            self.spawner
                .spawn_resident("mcp-shared-close", async move { base.close().await });
        }
    }
}

impl Lease {
    fn with_live<T>(&self, change: impl FnOnce(&mut Live) -> T) -> Option<T> {
        let mut state = self.entry.state.lock_unpoisoned();
        let live = state
            .live
            .as_mut()
            .filter(|live| live.generation == self.generation)?;
        Some(change(live))
    }

    /// Another session already holds the server's subscription of `uri`: this one joins it and sends nothing. Otherwise
    /// it must subscribe, after the unsubscribe of `uri` that is in flight (when there is one).
    pub(crate) fn wire_join(&self, uri: &str) -> WireJoin {
        self.with_live(|live| {
            let holders = live.wire.entry(uri.to_owned()).or_default();
            if !holders.is_empty() {
                holders.insert(self.subscriber);
                return WireJoin::Held;
            }
            WireJoin::Ask(
                live.unsubscribing
                    .get(uri)
                    .map(tokio::sync::watch::Sender::subscribe),
            )
        })
        .unwrap_or(WireJoin::Ask(None))
    }

    /// This session's `resources/subscribe` of `uri` reached the server.
    pub(crate) fn wire_add(&self, uri: &str) {
        self.with_live(|live| {
            live.wire
                .entry(uri.to_owned())
                .or_default()
                .insert(self.subscriber);
        });
    }

    /// This session leaves `uri`. `Some` when no session holds it any more and the caller must send the unsubscribe:
    /// the marker keeps other sessions' subscribes of `uri` waiting until it is dropped (on every exit path).
    pub(crate) fn wire_leave(&self, uri: &str) -> Option<UnsubscribeMarker> {
        self.with_live(|live| {
            let holders = live.wire.entry(uri.to_owned()).or_default();
            holders.remove(&self.subscriber);
            (holders.is_empty() && begin_unsubscribe(live, uri)).then(|| self.marker(uri))
        })
        .unwrap_or(Some(UnsubscribeMarker::none()))
    }

    fn marker(&self, uri: &str) -> UnsubscribeMarker {
        UnsubscribeMarker(Some((self.entry.clone(), self.generation, uri.to_owned())))
    }
}

/// An unsubscribe of a uri is in flight. Dropping it, whether the unsubscribe finished, failed or was cancelled, lets
/// the sessions that wait to subscribe the uri go on.
pub(crate) struct UnsubscribeMarker(Option<(Arc<Entry>, u64, String)>);

impl UnsubscribeMarker {
    /// The marker of an unshared connection: nothing waits on it.
    pub(crate) fn none() -> Self {
        Self(None)
    }
}

impl Drop for UnsubscribeMarker {
    fn drop(&mut self) {
        if let Some((entry, generation, uri)) = self.0.take() {
            end_unsubscribe(&entry, generation, &uri);
        }
    }
}

/// What a session does to subscribe a uri on a shared connection.
pub(crate) enum WireJoin {
    /// Another session holds the subscription already.
    Held,
    /// Send `resources/subscribe`, after the receiver says an unsubscribe in flight is done.
    Ask(Option<tokio::sync::watch::Receiver<()>>),
}

/// Marks an unsubscribe of `uri` as in flight; false when one already is (it serves this one too).
fn begin_unsubscribe(live: &mut Live, uri: &str) -> bool {
    if live.unsubscribing.contains_key(uri) {
        return false;
    }
    live.unsubscribing
        .insert(uri.to_owned(), tokio::sync::watch::channel(()).0);
    true
}

fn end_unsubscribe(entry: &Entry, generation: u64, uri: &str) {
    let mut state = entry.state.lock_unpoisoned();
    if let Some(live) = state
        .live
        .as_mut()
        .filter(|live| live.generation == generation)
    {
        live.unsubscribing.remove(uri);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.release();
    }
}

impl SharedConnections {
    pub(crate) fn new(spawner: Spawner) -> Arc<Self> {
        Arc::new(Self {
            spawner,
            entries: Mutex::default(),
        })
    }

    /// The live connections now (tests).
    #[cfg(test)]
    pub(crate) fn live(&self) -> usize {
        self.entries
            .lock_unpoisoned()
            .values()
            .filter(|entry| entry.state.lock_unpoisoned().live.is_some())
            .count()
    }

    /// Joins the live connection of `key`, or opens it with `open` when there is none.
    pub(crate) async fn acquire(
        self: &Arc<Self>,
        key: Key,
        open: impl Future<Output = Result<Session, ConnectFailure>>,
    ) -> Result<Session, ConnectFailure> {
        let entry = self
            .entries
            .lock_unpoisoned()
            .entry(key)
            .or_default()
            .clone();
        let _opening = loop {
            let mut settled = entry.settled.subscribe();
            {
                let mut state = entry.state.lock_unpoisoned();
                if let Some(session) = self.join(&entry, &mut state) {
                    return Ok(session);
                }
                if !state.opening {
                    state.opening = true;
                    break Opening(entry.clone());
                }
            }
            let _ = settled.changed().await;
        };
        let opened = open.await?;
        let Session {
            client,
            notices,
            capabilities,
            instructions,
        } = opened;
        let (generation, session) = {
            let mut state = entry.state.lock_unpoisoned();
            state.generation += 1;
            state.live = Some(Live {
                generation: state.generation,
                base: client,
                capabilities,
                instructions,
                subscribers: Vec::new(),
                next_subscriber: 0,
                wire: Default::default(),
                unsubscribing: Default::default(),
            });
            let generation = state.generation;
            let Some(session) = self.join(&entry, &mut state) else {
                return Err("the shared MCP connection closed while it was opened"
                    .to_owned()
                    .into());
            };
            (generation, session)
        };
        let pump = {
            let entry = entry.clone();
            async move {
                let mut notices = notices;
                loop {
                    let notice = notices.recv().await.unwrap_or(Notice::Closed {
                        reason: None,
                        session_expired: false,
                    });
                    let closed = matches!(notice, Notice::Closed { .. });
                    let mut state = entry.state.lock_unpoisoned();
                    let Some(live) = state
                        .live
                        .as_mut()
                        .filter(|live| live.generation == generation)
                    else {
                        return;
                    };
                    for (_, subscriber) in &live.subscribers {
                        subscriber.send(notice.clone());
                    }
                    if closed {
                        // A reconnect of a session opens a new connection instead of joining a dead one.
                        state.live = None;
                        return;
                    }
                }
            }
        };
        self.spawner.spawn_resident("mcp-shared-notices", pump);
        Ok(session)
    }

    fn join(&self, entry: &Arc<Entry>, state: &mut State) -> Option<Session> {
        let live = state.live.as_mut()?;
        if live.base.is_closed() {
            state.live = None;
            return None;
        }
        let (sender, receiver) = notices::channel();
        let subscriber = live.next_subscriber;
        live.next_subscriber += 1;
        live.subscribers.push((subscriber, sender));
        let lease = Lease {
            entry: entry.clone(),
            spawner: self.spawner.clone(),
            generation: live.generation,
            subscriber,
            released: AtomicBool::new(false),
        };
        Some(Session {
            client: live.base.share(lease),
            notices: receiver,
            capabilities: live.capabilities.clone(),
            instructions: live.instructions.clone(),
        })
    }
}
