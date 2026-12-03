//! Fork: the sessions with a request or a creation in flight (Node `sessionRequestCounts` and `sessionCreationIds`). The
//! server owns the registry: every non-deletion request holds a [`RequestGuard`] for the session ids it carries while
//! it runs, and a create holds a [`CreationGuard`] for its explicit id. Permanent deletion and purge read it through
//! `busy_session_ids`, so a request still in flight cannot race a purge that started before it.
//!
//! Node counts a request under the ids of `collectResidencySessionIds` (`sessionId`, the topic, `commands[].sessionId`)
//! and excludes the two deletion methods; a create claims only the id the caller gave (a generated id is not a
//! deletion target yet).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

/// The in-flight registry. Lock order: none is held across an await; each method takes its one lock briefly.
#[derive(Default)]
pub(crate) struct InFlight {
    requests: Mutex<HashMap<String, usize>>,
    creations: Mutex<HashSet<String>>,
    /// Fork: the sessions the resident pool is unloading (specs/fork-rust-session-resident-pool.md). A request for one
    /// waits in [`Self::admit`] until the unload ends, so it never reaches an actor that holds the release lease.
    /// Locked after `requests`.
    unloading: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
}

impl InFlight {
    /// Counts one request under each id (duplicates count once per request), without waiting for an unload: the tests
    /// use it to hold a session busy. The guard releases the counts on drop.
    #[cfg(test)]
    pub(crate) fn request(self: &Arc<Self>, ids: &[String]) -> RequestGuard {
        let requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        self.count(requests, ids)
    }

    fn count(
        self: &Arc<Self>,
        mut requests: std::sync::MutexGuard<'_, HashMap<String, usize>>,
        ids: &[String],
    ) -> RequestGuard {
        let mut unique: Vec<String> = Vec::new();
        for id in ids {
            if !unique.contains(id) {
                unique.push(id.clone());
            }
        }
        for id in &unique {
            *requests.entry(id.clone()).or_insert(0) += 1;
        }
        drop(requests);
        RequestGuard {
            registry: Arc::clone(self),
            ids: unique,
        }
    }

    /// The request entry: waits while any of `ids` is being unloaded, then counts the request as [`Self::request`] does.
    /// The unload check and the count happen under one lock, so an unload cannot start between them.
    pub(crate) async fn admit(self: &Arc<Self>, ids: &[String]) -> RequestGuard {
        loop {
            let unload = {
                let requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
                let unloading = self
                    .unloading
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match ids.iter().find_map(|id| unloading.get(id).cloned()) {
                    Some(unload) => unload,
                    None => {
                        drop(unloading);
                        return self.count(requests, ids);
                    }
                }
            };
            let notified = unload.notified();
            tokio::pin!(notified);
            // Registered before the unload is looked up again: the guard removes its entry before it notifies, so an
            // unload that ends in between is either seen as gone here or wakes this waiter.
            notified.as_mut().enable();
            let pending = self
                .unloading
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .any(|current| Arc::ptr_eq(current, &unload));
            if pending {
                notified.await;
            }
        }
    }

    /// Starts an unload of `id`: `None` when a request or create for it is in flight or another unload holds it.
    /// Requests for `id` wait until the guard drops.
    pub(crate) fn begin_unload(self: &Arc<Self>, id: &str) -> Option<UnloadGuard> {
        let requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        if requests.get(id).is_some_and(|count| *count > 0)
            || self
                .creations
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(id)
        {
            return None;
        }
        let mut unloading = self
            .unloading
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if unloading.contains_key(id) {
            return None;
        }
        unloading.insert(id.to_owned(), Arc::new(tokio::sync::Notify::new()));
        Some(UnloadGuard {
            registry: Arc::clone(self),
            id: id.to_owned(),
        })
    }

    /// Claims `id` for a create. `None` when a create for it is already in flight.
    pub(crate) fn claim_creation(self: &Arc<Self>, id: &str) -> Option<CreationGuard> {
        let mut creations = self
            .creations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        creations.insert(id.to_owned()).then(|| CreationGuard {
            registry: Arc::clone(self),
            id: id.to_owned(),
        })
    }

    /// Node's busy test for the request and creation counts of one session.
    pub(crate) fn busy(&self, id: &str) -> bool {
        let requested = self
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .is_some_and(|count| *count > 0);
        requested
            || self
                .creations
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(id)
    }
}

/// Holds the request counts of its ids until dropped.
pub(crate) struct RequestGuard {
    registry: Arc<InFlight>,
    ids: Vec<String>,
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        let mut requests = self
            .registry
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for id in &self.ids {
            if let Some(count) = requests.get_mut(id) {
                *count -= 1;
                if *count == 0 {
                    requests.remove(id);
                }
            }
        }
    }
}

/// Holds a creation claim until dropped.
pub(crate) struct CreationGuard {
    registry: Arc<InFlight>,
    id: String,
}

impl Drop for CreationGuard {
    fn drop(&mut self) {
        self.registry
            .creations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Holds an unload of one session; requests for it wait until it drops.
pub(crate) struct UnloadGuard {
    registry: Arc<InFlight>,
    id: String,
}

impl Drop for UnloadGuard {
    fn drop(&mut self) {
        let removed = self
            .registry
            .unloading
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
        if let Some(unload) = removed {
            unload.notify_waiters();
        }
    }
}
