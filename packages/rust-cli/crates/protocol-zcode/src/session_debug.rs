//! Fork: the debug records behind `session/debug` (specs/fork-rust-session-debug.md; Node `session-debug.ts`).
//!
//! [`SessionDebug`] is one session's record: the network entries and the rounds of its completed model requests, and
//! the cache totals of its main turn requests. A main session's record lives in its `Live`; the records of subagent
//! children live in [`ChildDebug`], a process-wide FIFO of 16 (Node's `detachedChildObservations`). Each record has one
//! writer: `Live::observe` for a main session, `Live::child_event` for a child.
//!
//! The kernel announces only completed requests, so an entry is always `model_request_completed`. The record holds
//! numbers, ids and names taken from the request's metering; it has no request or response data, so no header, key or
//! body can reach the snapshot.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;

use rust_cli_base::civil::civil_from_days;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_base::units;
use rust_cli_kernel_api::metering::{ModelCall, output_tps};
use rust_cli_kernel_api::model::QuerySource;
use serde_json::{Map, Value, json};

/// Node `SESSION_DEBUG_LIMITS`.
const ROUNDS_LIMIT: usize = 200;
const NETWORK_LIMIT: usize = 100;
/// Node `SESSION_DEBUG_LIMITS.dedupe`.
const KEYS_LIMIT: usize = 2_000;
/// Node `MAX_DETACHED_CHILD_OBSERVATIONS`.
const CHILDREN_LIMIT: usize = 16;

/// What a record needs from the moment of a request besides the request itself.
pub(crate) struct Moment<'a> {
    /// The turn the request belongs to (the entry's `traceId`); empty when no turn is known.
    pub trace_id: &'a str,
    /// The command of the turn, for a main thread request of a main session (the entry's `queryId`).
    pub query_id: Option<&'a str>,
    /// The record is a subagent child's: its own turn is the `QuerySource::Subagent` request, which Node stamps
    /// `main_turn` in the child session.
    pub child: bool,
}

#[derive(Debug, Clone, Copy)]
struct Cache {
    requests: u64,
    input: u64,
    cache_read: u64,
}

#[derive(Debug)]
pub(crate) struct SessionDebug {
    session: String,
    rounds: VecDeque<Value>,
    network: VecDeque<Value>,
    cache: Option<Cache>,
    /// Node `hasUnknownCacheUsage`: a main round without usage keeps the totals' hit rate unknown for good.
    unknown_cache: bool,
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl SessionDebug {
    pub(crate) fn new(session: &str) -> Self {
        Self {
            session: session.to_owned(),
            rounds: VecDeque::new(),
            network: VecDeque::new(),
            cache: None,
            unknown_cache: false,
            seen: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    /// Whether any request was recorded (Node: the session has an observation).
    pub(crate) fn has_records(&self) -> bool {
        !self.network.is_empty()
    }

    /// Node `remember`: false when the key is already held; the oldest key is dropped past the limit.
    fn remember(&mut self, key: &str) -> bool {
        if !self.seen.insert(key.to_owned()) {
            return false;
        }
        self.order.push_back(key.to_owned());
        if self.order.len() > KEYS_LIMIT
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        true
    }

    /// One completed model request (Node `applySessionDebugEvent`).
    pub(crate) fn observe(&mut self, call: &ModelCall, moment: &Moment<'_>) {
        let request = call.message.as_str();
        if !self.remember(request) {
            return;
        }
        let main_turn = match &call.source {
            QuerySource::MainThread => !moment.child,
            QuerySource::Subagent(_) => moment.child,
            _ => false,
        };
        let source = if main_turn {
            "main_turn"
        } else {
            call.source.request_name()
        };
        let duration = call.completed_at_ms.saturating_sub(call.started_at_ms);
        let first = call
            .first_content_at_ms
            .map(|at| at.saturating_sub(call.started_at_ms));
        let mut entry = Map::new();
        entry.insert("eventKey".into(), json!(request));
        entry.insert("traceId".into(), json!(moment.trace_id));
        entry.insert("recordedAt".into(), json!(call.completed_at_ms));
        entry.insert("statusType".into(), json!("model_request_completed"));
        entry.insert("requestId".into(), json!(request));
        entry.insert("providerId".into(), json!(call.selection.provider));
        entry.insert("modelId".into(), json!(call.selection.model));
        entry.insert("querySource".into(), json!(source));
        if let Some(query) = moment.query_id.filter(|_| main_turn) {
            entry.insert("queryId".into(), json!(query));
        }
        entry.insert("timestamp".into(), json!(iso(call.completed_at_ms)));
        entry.insert("attempt".into(), json!(u64::from(call.retries) + 1));
        entry.insert("durationMs".into(), json!(duration));
        entry.insert("requestHeaders".into(), json!({}));
        entry.insert("responseHeaders".into(), json!({}));
        entry.insert("requestHeaderCount".into(), json!(0));
        entry.insert("responseHeaderCount".into(), json!(0));
        self.network.push_back(Value::Object(entry));
        trim(&mut self.network, NETWORK_LIMIT);
        if !main_turn {
            return;
        }
        // Rust's input excludes the cache; Node's `inputTokens` is the total input, cache included.
        let usage = call.usage.as_ref().map(|usage| {
            (
                usage
                    .input_tokens
                    .saturating_add(usage.cache_creation_input_tokens)
                    .saturating_add(usage.cache_read_input_tokens),
                usage.output_tokens,
                usage.cache_read_input_tokens,
                usage.cache_creation_input_tokens,
            )
        });
        let generation = first
            .filter(|first| duration > *first)
            .map(|first| duration - first);
        self.unknown_cache |= usage.is_none();
        let previous = self.cache;
        let input = previous.map_or(0, |cache| cache.input) + usage.map_or(0, |usage| usage.0);
        let cache_read =
            previous.map_or(0, |cache| cache.cache_read) + usage.map_or(0, |usage| usage.2);
        let index = previous.map_or(0, |cache| cache.requests) + 1;
        self.cache = Some(Cache {
            requests: index,
            input,
            cache_read,
        });
        let mut round = Map::new();
        round.insert("eventKey".into(), json!(request));
        round.insert("requestId".into(), json!(request));
        round.insert("requestIndex".into(), json!(index));
        round.insert("recordedAt".into(), json!(call.completed_at_ms));
        let mut tokens = Map::new();
        if let Some((total_input, output, read, write)) = usage {
            tokens.insert("inputTokens".into(), json!(total_input));
            tokens.insert("outputTokens".into(), json!(output));
            tokens.insert(
                "totalTokens".into(),
                json!(total_input.saturating_add(output)),
            );
            tokens.insert("cachedInputTokens".into(), json!(read));
            tokens.insert("cachedWriteInputTokens".into(), json!(write));
        }
        round.insert("usage".into(), Value::Object(tokens));
        round.insert(
            "hitRate".into(),
            ratio(
                usage
                    .filter(|usage| usage.0 > 0)
                    .map(|usage| (usage.2, usage.0)),
            ),
        );
        round.insert("generationDurationMs".into(), json!(generation));
        round.insert(
            "tokensPerSecond".into(),
            json!(output_tps(usage.map(|usage| usage.1), generation)),
        );
        self.rounds.push_back(Value::Object(round));
        trim(&mut self.rounds, ROUNDS_LIMIT);
    }

    /// Node `SessionDebugSnapshot`: exactly the schema's keys (strict at every level).
    pub(crate) fn snapshot(&self) -> Value {
        let cache = self.cache.map(|cache| {
            json!({
                "hitRateRequestCount": cache.requests,
                "totalInputTokens": cache.input,
                "totalCacheReadTokens": cache.cache_read,
                "hitRate": if self.unknown_cache { Value::Null } else { ratio((cache.input > 0).then_some((cache.cache_read, cache.input))) },
            })
        });
        json!({
            "sessionId": self.session,
            "rounds": self.rounds,
            "networkEntries": self.network,
            "cache": cache,
        })
    }
}

/// `part / whole` as a JSON number; `null` when there is no pair.
#[allow(clippy::cast_precision_loss)]
fn ratio(pair: Option<(u64, u64)>) -> Value {
    pair.map_or(Value::Null, |(part, whole)| {
        json!(part as f64 / whole as f64)
    })
}

/// Keeps the newest `limit` items.
fn trim(items: &mut VecDeque<Value>, limit: usize) {
    while items.len() > limit {
        items.pop_front();
    }
}

/// Node `new Date(ms).toISOString()` for the years a clock reads.
fn iso(ms: u64) -> String {
    let days = i64::try_from(ms / units::MS_PER_DAY).unwrap_or(i64::MAX);
    let (year, month, date) = civil_from_days(days);
    let within = ms % units::MS_PER_DAY;
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}.{:03}Z",
        within / units::MS_PER_HOUR,
        within % units::MS_PER_HOUR / units::MS_PER_MINUTE,
        within % units::MS_PER_MINUTE / units::MS_PER_SECOND,
        within % units::MS_PER_SECOND
    )
}

/// The records of subagent children: a FIFO of 16 by child session id. A child that is not among the last 16 new ones
/// is forgotten; a child already held keeps its place when it is observed again. A child's record outlives its run:
/// the open pane and the running row read it after the run ends.
#[derive(Default)]
pub(crate) struct ChildDebug {
    children: Mutex<VecDeque<(String, SessionDebug)>>,
}

impl ChildDebug {
    pub(crate) fn observe(&self, child: &str, call: &ModelCall, trace_id: &str) {
        let mut children = self.children.lock_unpoisoned();
        let at = match children.iter().position(|(id, _)| id == child) {
            Some(at) => at,
            None => {
                if children.len() >= CHILDREN_LIMIT {
                    children.pop_front();
                }
                children.push_back((child.to_owned(), SessionDebug::new(child)));
                children.len() - 1
            }
        };
        children[at].1.observe(
            call,
            &Moment {
                trace_id,
                query_id: None,
                child: true,
            },
        );
    }

    pub(crate) fn snapshot(&self, child: &str) -> Option<Value> {
        self.children
            .lock_unpoisoned()
            .iter()
            .find(|(id, _)| id == child)
            .map(|(_, record)| record.snapshot())
    }
}

#[cfg(test)]
#[path = "session_debug_tests.rs"]
mod tests;
