//! 打开着的会话：会话桥的接收方。每个会话一份投影与一个 `conversation/<sessionId>` 主题；内核事件 → 投影 → 增量，
//! 窗口到期时发给已经开始的订阅者；会话列表的行变了时更新会话列表。
//!
//! 投影与主题日志在一把锁里，只在计算时短暂持有；发帧的工作（事件、窗口、首帧、协议配置的变化）都在会话的泵任务里按
//! 顺序做（protocol-core 的会话桥），所以首帧之后的增量只给一次，首帧与增量不交错。

use rust_cli_base::sync::LockUnpoisoned;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use rust_cli_kernel_api::session_api::{
    KernelEvent, SequencedEvent, SessionHandle, SessionView, TurnOutcome,
};
use rust_cli_protocol_core::delivery::TopicLog;
use rust_cli_protocol_core::sessions::SessionSink;
use serde_json::{Value, json};

use crate::context::Context;
use crate::index::{Summary, Topics};
use crate::projection::state::{Followup, Phase};
use crate::projection::{InputMeta, Projection};
use crate::telemetry::{Observed, Provider, Role, Telemetry};
use crate::wire::Purpose;

/// Fork: the session ID prefix of a subagent's child session (node-store `NodeIds::subagent`).
pub(crate) const SUBAGENT_SESSION_PREFIX: &str = "sess_subagent_";

/// Fork: whether a session's summary goes to the sessions index. A subagent's child session is not a task: Node's
/// cold list skips `subagent_child` and its gateway publishes no index row for it, so the sidebar lists only the parent.
pub(crate) fn listed_in_sessions_index(kind: rust_cli_kernel_api::store::SessionKind) -> bool {
    kind != rust_cli_kernel_api::store::SessionKind::Subagent
}

/// Fork: the selected model as the telemetry facts name it (crate::telemetry).
fn provider_of(projection: &Projection) -> Provider {
    let (selection, _, _) = projection.current_config();
    provider_for(projection, selection)
}

/// Fork: a model as the telemetry facts name it, with its kind and host from the directory.
fn provider_for(
    projection: &Projection,
    selection: rust_cli_kernel_api::model::ModelSelection,
) -> Provider {
    use rust_cli_kernel_api::provider::WireProtocol;
    let entry = projection.catalog_entry_for(&selection);
    Provider {
        provider: selection.provider,
        model: selection.model,
        kind: entry.map(|entry| {
            match entry.protocol {
                WireProtocol::AnthropicMessages => "anthropic",
                WireProtocol::OpenAiChatCompletions => "openai-compatible",
                WireProtocol::OpenAiResponses => "openai-responses",
            }
            .to_owned()
        }),
        host: entry.and_then(|entry| entry.host.clone()),
    }
}

pub const CONVERSATION_PREFIX: &str = "conversation/";

struct State {
    projection: Projection,
    log: TopicLog<Value>,
    /// 最后一次发出去的会话列表行（活动时间记成 0，不参与比较）。
    summary: Option<Value>,
    /// Fork: `submissionPreparation` while a durable first submission is still preparing.
    preparation: Option<Value>,
    /// Fork: the prepared worktree and the execution worktree (crate::worktree).
    worktree: crate::worktree::Facts,
    /// Fork: events up to this seq are already in the view the projection was rebuilt from.
    skip_through: u64,
    /// Fork: the subagent table watcher ([`Live::watch_subagents`]).
    watcher: Option<rust_cli_base::Task<()>>,
    /// Fork (9.52): the watcher of the workflow run set ([`Live::watch_background_runs`]).
    runs_watcher: Option<rust_cli_base::Task<()>>,
    /// Fork: an event that can change the background ledger was projected; the next flush re-reads it.
    shells_dirty: bool,
    /// Fork (slice 3 layer B): a turn edge happened while the session had an off-peak run; the next flush re-reads the
    /// run's work (`OffPeakRuns::refresh_work`).
    off_peak_dirty: bool,
    /// Fork: the conversation telemetry facts (crate::telemetry); None for a subagent's child session, whose facts
    /// the parent reports from the child's live run.
    telemetry: Option<Telemetry>,
    /// Fork: the session's `session/debug` record (crate::session_debug); it goes with the `Live`.
    debug: crate::session_debug::SessionDebug,
    /// Fork: the subagent runs read for the telemetry facts (crate::child_runs) and their open watch tasks.
    child_runs: crate::child_runs::ChildRuns,
    watches: std::collections::HashMap<String, rust_cli_base::Task<()>>,
    /// Fork: facts waiting for the next write, in order.
    facts: Vec<Value>,
    /// Fork: model request metrics waiting for the next write, in order (`v4/telemetry/model-request-metrics`).
    metrics: Vec<Value>,
    /// Fork (specs/fork-rust-plugin-ui-tool-result.md): `v4/plugin-ui/tool-result` params waiting for the next write,
    /// in event order. Sent before the frames of that write, as Node sends it at ingest and flushes frames later.
    plugin_ui: Vec<Value>,
    /// Fork (9.61): the session's `workflowRuns`, folded from the run progress deltas, for the row's `workflowActivity`.
    workflow_runs: Option<rust_cli_node_store::WorkflowRunsState>,
    /// Fork (specs/fork-rust-activity-summary.md): the session's `activitySummaryDismissed`, set by a real user input
    /// and released as its items run again.
    activity_summary: Option<Value>,
    /// Fork (specs/fork-rust-completed-activity-count.md): the session's `completedActivityCount` outcomes, and the
    /// value last sent to the subscribers (the snapshot always carries the current one).
    completed_activity: crate::fork::completed_activity::CompletedActivity,
    completed_sent: Option<u64>,
    /// Fork (specs/fork-rust-activity-summary.md, rule 5): the time of the stored history's last real input, which
    /// the cold seed of `activitySummaryDismissed` needs; `None` for a session with no stored input.
    stored_input_at: Option<u64>,
    /// Fork (specs/fork-rust-activity-summary.md, rule 5): children the store reports ended. A cold open redraws a
    /// finished background Agent as a running row from its stored `async_launched` display, and an empty kernel
    /// table does not settle it, so rule 3 must not read that row as running. The table lifts an id when it lists
    /// the child running.
    settled_children: std::collections::HashSet<String>,
}

/// 锁里算好、锁外写出的东西：（订阅、区间、payload）与变了的会话列表行。
struct Outgoing {
    frames: Vec<(String, (u64, u64), Value)>,
    summary: Option<Value>,
    facts: Vec<Value>,
    metrics: Vec<Value>,
    plugin_ui: Vec<Value>,
}

/// Fork: starts watch `id` on a subagent child's runs for the parent's telemetry (child, watch ID, whether the child
/// looked alive; set by the server, which owns the spawner); None when the kernel keeps no live runs.
pub(crate) type ChildWatch =
    dyn Fn(&str, u64, bool) -> Option<rust_cli_base::Task<()>> + Send + Sync;

pub struct Live {
    /// Fork (D2): the generation of this Live's screenshot port binding; drop removes only that binding.
    screenshot_binding: u64,
    context: Arc<Context>,
    topics: Arc<Topics>,
    session: String,
    workspace: String,
    created_at: u64,
    /// Fork: the session this fork child was forked from, reported in its sessions-index row (None for any other session).
    fork_parent: Option<String>,
    /// Fork: reads the view again after the history is rewritten.
    handle: Arc<dyn SessionHandle>,
    state: Mutex<State>,
    /// Fork: counts finished rebuilds, so a command that rewrites the history can wait for the projection to be
    /// rebuilt before it submits more input (see [`Self::rebuilds`]).
    rebuilds: tokio::sync::watch::Sender<u64>,
    /// Fork: the queue items a `sendQueuedNow` is promoting (Node `reserveQueueItem`): a second promotion of the
    /// same item is refused instead of preempting the turn the first one started.
    promotions: crate::reservations::Reservations,
    /// Fork: one model or mode switch at a time ([`Self::config_switch`]). A semaphore, not a Mutex: the lint policy
    /// forbids holding a tokio MutexGuard across an await.
    config_switches: tokio::sync::Semaphore,
    /// Fork: see [`ChildWatch`].
    child_watch: std::sync::OnceLock<Box<ChildWatch>>,
    /// Fork: the summary goes to the sessions index ([`listed_in_sessions_index`]).
    indexed: bool,
    /// Fork: the last App input's `admissionSeq` (Node `CommandInbox`, per session from 1, in memory).
    admissions: std::sync::atomic::AtomicU64,
    /// Fork: workspace trust banner reads. A read takes a ticket before it touches the stores, and the pump applies
    /// a result only if no later read was applied first, so an input's read that started before a trust decision
    /// cannot overwrite the decision's banners.
    admission_tickets: std::sync::atomic::AtomicU64,
    admission_applied: std::sync::atomic::AtomicU64,
    /// Fork: the session's workspace hook review flow (`fork/hook_review.rs`).
    pub(crate) hook_review: crate::fork::hook_review::SessionReview,
    /// Fork: set while the store may still hold the session as a draft (specs/fork-agent-runtime-selection.md
    /// "Draft prewarm in Rust mode"). The store owns that fact; a draft never becomes one again, so the probe is
    /// dropped the first time the store says the session has its row.
    draft_probe: Mutex<Option<Arc<dyn rust_cli_kernel_api::store::StoreQueries>>>,
    /// Fork (specs/fork-rust-completed-activity-count.md): the store reads of the full-history seed, set at the open.
    activity_queries: Mutex<Option<Arc<dyn rust_cli_kernel_api::store::StoreQueries>>>,
    /// Fork: the session's incognito profile, frozen at creation (the row's `fork_incognito`), or at the activation of a
    /// prepared execution worktree, whose reserved row has none ([`Live::freeze_incognito`]). Set once.
    incognito: std::sync::OnceLock<rust_cli_kernel_api::incognito::IncognitoProfile>,
}

/// Fork: the stored facts a cold open restores (crate::server::Server::live). They are read before the bridge
/// opens and set when the projection is made, so a concurrent open of the same session never writes them a second
/// time over a later change (an activation, a completed submission).
#[derive(Debug, Default)]
pub struct Restored {
    /// The workspace the session is listed under when it runs elsewhere (an execution worktree, whose view root is
    /// the worktree); `None` lists it under the view's root.
    pub listed: Option<String>,
    /// The prepared worktree and the execution worktree (crate::worktree).
    pub worktree: crate::worktree::Facts,
    /// A still-preparing first submission (crate::preparation), as exposed in the snapshot.
    pub preparation: Option<Value>,
    /// B1.1: the stored managed-worktree creation fact (crate::worktree `CREATION_KIND`), seeding the
    /// `worktreeCreated` marker row the first turn draws.
    pub worktree_creation: Option<Value>,
    /// Fork: the store's state of the session's conversation share (`sharedContextImport` of the snapshot).
    pub shared_context: Option<Value>,
}

impl Live {
    pub fn new(
        context: Arc<Context>,
        topics: Arc<Topics>,
        handle: Arc<dyn SessionHandle>,
        view: &SessionView,
        followup: Followup,
        catalog: Arc<[rust_cli_kernel_api::provider::CatalogModel]>,
        restored: Restored,
    ) -> Self {
        let Restored {
            listed,
            worktree,
            preparation,
            worktree_creation,
            shared_context,
        } = restored;
        // Fork (D2): the end-of-turn screenshot of this session goes through this server's helper.
        let screenshot_binding = rust_cli_kernel_api::browser_turn::bind(
            view.meta.id.as_str(),
            Arc::new(
                crate::fork::browser_turn_screenshot::HelperTurnScreenshots {
                    context: context.clone(),
                },
            ),
        );
        let levels = view.selection.reasoning.iter().cloned().collect();
        // A subagent's child session (`sess_subagent_<agentId>`) is reported by its parent.
        let telemetry = (!view.meta.id.as_str().starts_with(SUBAGENT_SESSION_PREFIX))
            .then(|| Telemetry::new(view.meta.id.as_str(), Role::Main))
            .map(|mut telemetry| {
                // The session's stored real inputs: the next one is not its first message.
                let prior = view
                    .messages
                    .iter()
                    .filter(|message| {
                        matches!(
                            message,
                            rust_cli_kernel_api::message::Message::User(user)
                                if user.origin == rust_cli_kernel_api::message::UserOrigin::Human
                        )
                    })
                    .count();
                telemetry.seed_inputs(u32::try_from(prior).unwrap_or(u32::MAX));
                telemetry
            });
        let epoch = context.fresh("epoch");
        let workspace = listed.unwrap_or_else(|| view.meta.workspace.root.as_str().to_owned());
        context.register(view.meta.id.as_str(), &workspace);
        let completed_activity =
            crate::fork::completed_activity::CompletedActivity::opened(!view.messages.is_empty());
        let completed_sent = completed_activity.count();
        Self {
            session: view.meta.id.as_str().to_owned(),
            screenshot_binding,
            workspace,
            created_at: view.meta.created_at_ms,
            fork_parent: view
                .meta
                .parent
                .as_ref()
                .filter(|_| view.meta.kind == rust_cli_kernel_api::store::SessionKind::Fork)
                // A selection side chat is a hidden child of its parent, not a forked task (it also has kind Fork): the
                // history it copied ends in the side-chat boundary reminder, which marks it.
                .filter(|_| {
                    !view.messages.iter().any(|message| {
                        matches!(message, rust_cli_kernel_api::message::Message::Attachment(attachment)
                            if attachment.source == rust_cli_kernel_api::store::SELECTION_SIDE_CHAT_SOURCE)
                    })
                })
                .map(|parent| parent.as_str().to_owned()),
            handle,
            state: Mutex::new(State {
                // B1.1: the stored creation fact seeds the worktreeCreated marker (crate::worktree); the
                // history's first turn draws it as the view is read.
                projection: Projection::from_view_with_creation(
                    view,
                    followup,
                    levels,
                    worktree_creation,
                )
                .with_catalog(catalog)
                .with_shared_context(shared_context),
                log: TopicLog::with_base(epoch, view.last_seq),
                summary: None,
                preparation,
                worktree,
                skip_through: view.last_seq,
                watcher: None,
                runs_watcher: None,
                shells_dirty: false,
                off_peak_dirty: false,
                telemetry,
                debug: crate::session_debug::SessionDebug::new(view.meta.id.as_str()),
                child_runs: crate::child_runs::ChildRuns::default(),
                watches: std::collections::HashMap::new(),
                facts: Vec::new(),
                metrics: Vec::new(),
                plugin_ui: Vec::new(),
                workflow_runs: None,
                activity_summary: None,
                completed_activity,
                completed_sent,
                stored_input_at: crate::projection::last_input_at(view),
                settled_children: std::collections::HashSet::new(),
            }),
            context,
            topics,
            rebuilds: tokio::sync::watch::Sender::new(0),
            promotions: crate::reservations::Reservations::default(),
            config_switches: tokio::sync::Semaphore::new(1),
            child_watch: std::sync::OnceLock::new(),
            indexed: listed_in_sessions_index(view.meta.kind),
            admissions: std::sync::atomic::AtomicU64::new(0),
            admission_tickets: std::sync::atomic::AtomicU64::new(0),
            admission_applied: std::sync::atomic::AtomicU64::new(0),
            hook_review: crate::fork::hook_review::SessionReview::default(),
            draft_probe: Mutex::new(None),
            activity_queries: Mutex::new(None),
            incognito: view
                .meta
                .incognito
                .map_or_else(std::sync::OnceLock::new, std::sync::OnceLock::from),
        }
    }

    /// Fork: the session's switch turn (Node `runSessionModelConfigMutation`): a model switch, a draft's config at its
    /// activation and an edit's model read the session's config and send their commands while holding it, so
    /// concurrent requests (each runs on its own task) apply in arrival order and none decides "unchanged" or reads
    /// the model before the previous one is applied. Node's mutation covers model and reasoning only (its `setMode`
    /// is synchronous); the mode switch here awaits the actor, so it takes the turn too, which is harmless.
    pub(crate) async fn config_switch(
        &self,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, &'static str> {
        self.config_switches
            .acquire()
            .await
            .map_err(|_| "the session's switch gate is closed")
    }

    /// Fork: admits one App input: its `admissionSeq` and `admittedAt` (ms) for the input intent.
    pub fn admit(&self) -> (u64, u64) {
        let seq = self
            .admissions
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        (seq, self.context.now())
    }

    /// Fork: the session opened as a store draft; its row stays out of the sessions index until the store
    /// persists it (Node `isDraftSession`), so an abandoned prewarm never shows as a new task.
    pub(crate) fn set_draft_probe(
        &self,
        queries: Arc<dyn rust_cli_kernel_api::store::StoreQueries>,
    ) {
        *self.draft_probe.lock_unpoisoned() = Some(queries);
    }

    /// Fork: whether the session is still a draft without a row (see [`Self::set_draft_probe`]). A draft dropped by
    /// a deferred close counts too: the bridge and the pump outlive the drop briefly, and a flush in that window
    /// must not publish a session that has no row.
    async fn still_draft(&self) -> bool {
        let Some(queries) = self.draft_probe.lock_unpoisoned().clone() else {
            return false;
        };
        let session = rust_cli_kernel_api::ids::SessionId::new(self.session.as_str());
        if queries.is_rowless_draft(&session).await.unwrap_or(false) {
            return true;
        }
        self.draft_probe.lock_unpoisoned().take();
        false
    }

    /// Fork: the session's incognito profile (None for a normal session).
    pub(crate) fn incognito(&self) -> Option<rust_cli_kernel_api::incognito::IncognitoProfile> {
        self.incognito.get().copied()
    }

    /// Fork: the profile a prepared worktree's activation froze (`worktree::activate`, after the kernel recorded it).
    /// The summary carries the flag from the next publish on (the activation publishes the worktree facts).
    pub(crate) fn freeze_incognito(
        &self,
        profile: rust_cli_kernel_api::incognito::IncognitoProfile,
    ) {
        let _ = self.incognito.set(profile);
    }

    /// Fork: see [`ChildWatch`]; set once when the server opens the session.
    pub(crate) fn set_child_watch(&self, watch: Box<ChildWatch>) {
        let _ = self.child_watch.set(watch);
    }

    /// Fork: the session handle (the server's child watch reads subagent runs through it).
    pub(crate) fn handle(&self) -> &Arc<dyn SessionHandle> {
        &self.handle
    }

    /// Fork: one item of watch `watch` on a subagent child's run feed (`None`: the feed ended), reported as the
    /// child's telemetry facts (crate::child_runs). In the session's pump task, after the parent's own facts of the
    /// same moment.
    pub(crate) async fn child_event(
        &self,
        child: &str,
        watch: u64,
        replayed: bool,
        item: Option<rust_cli_kernel_api::agents::ChildLive>,
    ) {
        let now = self.context.now();
        let (outgoing, reopen) = {
            let mut state = self.state();
            let state = &mut *state;
            let projection = &state.projection;
            let read = state
                .child_runs
                .item(child, watch, replayed, item, now, &|selection| {
                    provider_for(projection, selection.clone())
                });
            state.facts.extend(read.facts);
            state.metrics.extend(read.metrics);
            if let Some((call, trace)) = &read.debug {
                self.context.child_debug.observe(child, call, trace);
            }
            if let Some((notice, trace, provider)) = &read.debug_notice {
                self.context.child_debug.notice(
                    child,
                    notice,
                    &crate::session_debug::Identity {
                        trace_id: trace,
                        query_id: None,
                        provider: &provider.provider,
                        model: &provider.model,
                        source: "subagent",
                        now_ms: now,
                    },
                );
            }
            // Facts and metrics drain together, as `collect` does: a metric buffered earlier in this batch is not held
            // back until the next write.
            (
                Outgoing {
                    frames: Vec::new(),
                    summary: None,
                    facts: std::mem::take(&mut state.facts),
                    metrics: std::mem::take(&mut state.metrics),
                    plugin_ui: std::mem::take(&mut state.plugin_ui),
                },
                read.reopen,
            )
        };
        if reopen {
            self.watch_children(vec![(child.to_owned(), true)]);
        }
        self.write(outgoing).await;
    }

    /// Fork: the subagent facts of the projection's rows; returns the children whose runs to read (alive).
    fn subagent_facts(
        state: &mut State,
        scope: &'static str,
        seq: u64,
        now: u64,
    ) -> Vec<(String, bool)> {
        let links = state.projection.subagent_links();
        let provider = provider_of(&state.projection);
        let Some(telemetry) = &mut state.telemetry else {
            return Vec::new();
        };
        let mut facts = Vec::new();
        let spawned = telemetry.subagents(
            &links,
            &Observed {
                scope,
                seq,
                now,
                provider: &provider,
                automation: None,
            },
            &mut facts,
        );
        state.facts.extend(facts);
        spawned.into_iter().map(|child| (child, true)).collect()
    }

    /// Fork: opens a watch on each child that has none (child, whether it looked alive).
    fn watch_children(&self, children: Vec<(String, bool)>) {
        let Some(watch) = self.child_watch.get() else {
            return;
        };
        for (child, alive) in children {
            let Some(id) = self.state().child_runs.open(&child) else {
                continue;
            };
            let task = watch(&child, id, alive);
            let mut state = self.state();
            match task {
                Some(task) => {
                    if let Some(previous) = state.watches.insert(child, task) {
                        previous.abort();
                    }
                }
                None => state.child_runs.closed(&child, id),
            }
        }
    }

    /// Fork: the store moved the session's share (a reservation, a release, a discard): its new state goes to the
    /// subscribers as one `state.updated` (Node `updateSharedContextImport`). In the session's pump task.
    pub async fn shared_context_changed(&self, shared: Value) {
        let outgoing = {
            let mut state = self.state();
            let Some(delta) = state.projection.shared_context_changed(shared) else {
                return;
            };
            state.log.record(vec![delta]);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: reserves a queue item for one promotion; `None` while another promotion holds it.
    pub fn reserve_promotion(&self, item: &str) -> Option<crate::reservations::Reservation<'_>> {
        self.promotions.reserve(item)
    }

    /// Fork: a receiver of the rebuild count. The rebuild reads the session view when the pump reaches
    /// `HistoryRewritten` and skips every event the view already holds; input submitted before that read lands in
    /// the view only once its turn ends, so its turn's events would be skipped and its rows never shown. Commands
    /// that rewind and then submit wait for the next rebuild between the two.
    pub fn rebuilds(&self) -> tokio::sync::watch::Receiver<u64> {
        self.rebuilds.subscribe()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock_unpoisoned()
    }

    /// Fork: the session's `session/debug` snapshot, `None` while nothing was recorded (a child pane's `Live`, or a
    /// session before its first completed request).
    pub(crate) fn debug_snapshot(&self) -> Option<Value> {
        let state = self.state();
        state.debug.has_records().then(|| state.debug.snapshot())
    }

    /// Fork: the empty `session/debug` snapshot of this session.
    pub(crate) fn empty_debug_snapshot(&self) -> Value {
        crate::session_debug::SessionDebug::new(&self.session).snapshot()
    }

    /// The current snapshot, for tests.
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Value {
        let state = self.state();
        snapshot_of(&state, 0)
    }

    pub fn topic(&self) -> String {
        format!("{CONVERSATION_PREFIX}{}", self.session)
    }

    /// 登记订阅（还没有首帧），返回主题的代际标识。
    pub fn subscribe(&self, subscription: &str, connection: &str) -> String {
        let mut state = self.state();
        if let Some(replaced) = state.log.subscribe(subscription, connection) {
            self.context.forget(&replaced);
        }
        state.log.epoch().to_owned()
    }

    /// 发首帧（当前的快照）。在会话的泵任务里调用（`Bridged::run`）。
    pub async fn start(&self, subscription: &str, purpose: Purpose) {
        let (range, payload) = {
            let mut state = self.state();
            let Some(seq) = state.log.start(subscription) else {
                return;
            };
            let mut snapshot = snapshot_of(&state, seq);
            if let Some(preparation) = &state.preparation {
                snapshot["meta"]["submissionPreparation"] = preparation.clone();
            }
            state.worktree.decorate_meta(&mut snapshot["meta"]);
            ((0, seq), json!({"kind": "snapshot", "snapshot": snapshot}))
        };
        self.context
            .frame(&self.topic(), subscription, range, payload, purpose)
            .await;
    }

    /// 重新同步：订阅回到“还没有首帧”。订阅不在时返回 None，否则给代际标识。
    pub fn restart(&self, subscription: &str) -> Option<String> {
        let mut state = self.state();
        state
            .log
            .restart(subscription)
            .then(|| state.log.epoch().to_owned())
    }

    pub fn unsubscribe(&self, subscription: &str) -> bool {
        let removed = self.state().log.unsubscribe(subscription);
        if removed {
            self.context.forget(subscription);
        }
        removed
    }

    /// Fork: a conversation subscriber is attached (Node `hasConversationSubscribers`), one of the resident pool's
    /// protection facts (specs/fork-rust-session-resident-pool.md).
    pub fn subscribed(&self) -> bool {
        !self.state().log.subscribers().is_empty()
    }

    pub fn drop_connection(&self, connection: &str) {
        let gone = self.state().log.drop_connection(connection);
        for subscription in gone {
            self.context.forget(&subscription);
        }
    }

    pub fn remember_input(&self, command: &str, meta: InputMeta) {
        self.state().projection.remember_input(command, meta);
    }

    /// Fork: see [`Projection::remember_promotion`].
    pub fn remember_promotion(&self, fresh: &str, source: &str) {
        self.state().projection.remember_promotion(fresh, source);
    }

    /// Fork: see [`Projection::attachment_mime`].
    pub fn attachment_mime(&self, reference: &str) -> Option<(String, bool)> {
        self.state().projection.attachment_mime(reference)
    }

    /// Fork: see [`crate::projection::Projection::attachment_source`].
    pub fn attachment_source(
        &self,
        reference: &str,
    ) -> Option<crate::projection::AttachmentSource> {
        self.state().projection.attachment_source(reference)
    }

    /// Fork: see [`crate::projection::Projection::row_attachment`].
    pub fn row_attachment(
        &self,
        row_id: u64,
        entity: &str,
        index: usize,
        reference: &str,
    ) -> Option<crate::projection::AttachmentSource> {
        self.state()
            .projection
            .row_attachment(row_id, entity, index, reference)
    }

    /// Fork: see [`crate::projection::Projection::row_chip_mime`].
    pub fn row_chip_mime(
        &self,
        row_id: u64,
        entity: &str,
        index: usize,
        reference: &str,
    ) -> Option<(String, bool)> {
        self.state()
            .projection
            .row_chip_mime(row_id, entity, index, reference)
    }

    /// 用户拒绝了这个工具调用：之后它的结果投成 cancelled（与 Node 相同）。
    pub fn deny(&self, tool_use: &rust_cli_kernel_api::ids::ToolUseId) {
        self.state().projection.deny(tool_use.as_str());
    }

    /// Fork: see [`crate::projection::Projection::seed_external_agent_config`].
    pub fn seed_external_agent_config(
        &self,
        agent: &str,
        options: &[rust_cli_kernel_api::external_agent_config::ExternalAgentConfigOption],
    ) {
        self.state()
            .projection
            .seed_external_agent_config(agent, options);
    }

    /// Fork: see [`crate::projection::Projection::current_config`].
    pub fn current_config(
        &self,
    ) -> (
        rust_cli_kernel_api::model::ModelSelection,
        rust_cli_kernel_api::permission::PermissionMode,
        bool,
    ) {
        self.state().projection.current_config()
    }

    /// Fork: see [`Projection::row_target`].
    pub fn row_target(
        &self,
        row_id: u64,
        entity: &str,
        action: crate::projection::RowAction,
    ) -> Result<crate::projection::RowTarget, crate::projection::TargetMiss> {
        self.state().projection.row_target(row_id, entity, action)
    }

    /// Fork: see [`Projection::mark_target`].
    pub fn mark_target(
        &self,
        row_id: u64,
        entity: &str,
        kind: crate::projection::MarkKind,
    ) -> Result<String, crate::projection::TargetMiss> {
        self.state().projection.mark_target(row_id, entity, kind)
    }

    /// Fork: see [`Projection::fork_target`].
    pub fn fork_target(
        &self,
        row_id: u64,
        entity: &str,
    ) -> Result<String, crate::projection::TargetMiss> {
        self.state().projection.fork_target(row_id, entity)
    }

    /// Fork: the `v4/conversation/plans` catalog with the topic position it was read at.
    /// Fork: the terminal status the notification of background command `task` reported.
    pub fn notified_status(&self, task: &str) -> Option<String> {
        self.state()
            .projection
            .notified_status(task)
            .map(str::to_owned)
    }

    /// Fork: the output file the notification of background command `task` named.
    pub fn notified_output(&self, task: &str) -> Option<String> {
        self.state()
            .projection
            .notified_output(task)
            .map(str::to_owned)
    }

    pub fn plans(&self) -> Value {
        let state = self.state();
        json!({"plans": state.projection.plans(), "atSeq": state.log.seq(),
            "atLogEpoch": state.log.epoch()})
    }

    /// Fork: one `v4/conversation/rowsRange` page with the topic position it was read at.
    pub fn rows_range(&self, before: Option<u64>, limit: usize) -> Value {
        let state = self.state();
        let (rows, more) = state.projection.rows_range(before, limit);
        crate::projection::rows_range::result(
            rows,
            more,
            state.log.seq(),
            state.projection.revision(),
            state.log.epoch(),
        )
    }

    pub fn followup(&self) -> Followup {
        self.state().projection.followup()
    }

    /// Fork: whether the session is busy for permanent deletion and purge (Node `readSessionBusyState`): a turn runs,
    /// an interaction waits for an answer, or inputs are queued behind the turn.
    pub fn residency_busy(&self) -> bool {
        let state = self.state();
        state.projection.phase() == Phase::Running
            || state.projection.has_pending_interactions()
            || state.projection.has_queue()
    }

    /// 投影的阶段与 revision（命令裁决的读数；revision 来自会话 actor）。
    pub fn status(&self) -> (Phase, u64) {
        let state = self.state();
        (state.projection.phase(), state.projection.revision())
    }

    /// 协议保存的配置变了：记一组增量并发出。在会话的泵任务里调用。
    pub async fn set_followup(&self, followup: Followup) {
        let outgoing = {
            let mut state = self.state();
            let delta = state.projection.set_followup(followup);
            state.log.record(vec![delta]);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork (specs/fork-rust-node-helper.md F3, `helper/session/delta`): one of the helper's live-only plugin UI deltas.
    /// It goes to the subscribers in the session's frame order and never into the projection, so a snapshot or rebuild
    /// does not show it (Node's sequence-0 events). In the session's pump task.
    pub async fn plugin_ui(&self, delta: Value) {
        let outgoing = {
            let mut state = self.state();
            state.log.record(vec![delta]);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork (specs/fork-rust-workflow-engine.md, 9.34): a run's projection deltas, from the run progress port. They go to
    /// the subscribers in the session's frame order and are not kept in the session projection (the run's state lives in
    /// the run service's projection, and cold reads come from the journal). In the session's pump task.
    pub async fn workflow_runs_changed(&self, deltas: Vec<Value>) {
        let outgoing = {
            let mut state = self.state();
            state.workflow_runs = rust_cli_node_store::apply_workflow_run_deltas(
                state.workflow_runs.as_ref(),
                &deltas,
            );
            if let Some(runs) = state.workflow_runs.take() {
                state.completed_activity.fold_runs(&runs.runs);
                state.workflow_runs = Some(runs);
            }
            state.log.record(deltas);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: a ticket for a banner read, taken before the read (see [`Self::set_admission`]).
    pub fn admission_ticket(&self) -> u64 {
        self.admission_tickets
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
    }

    /// Fork: the workspace trust banners (see [`crate::projection::Projection::set_admission`]) read under `ticket`.
    /// In the session's pump task, like every other frame of the session; a result older than one already applied
    /// is dropped.
    pub async fn set_admission(&self, admission: crate::fork::Admission, ticket: u64) {
        use std::sync::atomic::Ordering;
        if ticket < self.admission_applied.load(Ordering::Relaxed) {
            return;
        }
        self.admission_applied.store(ticket, Ordering::Relaxed);
        let outgoing = {
            let mut state = self.state();
            let Some(delta) = state.projection.set_admission(admission) else {
                return;
            };
            state.log.record(vec![delta]);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: publishes (`Some`) or removes (`None` with the id) the session's workspace hook review interaction. In
    /// the session's pump task, like every other frame of the session.
    pub async fn hook_review(&self, change: crate::fork::hook_review::Change) {
        use crate::fork::hook_review::Change;
        let outgoing = {
            let mut state = self.state();
            let delta = match change {
                Change::Put(interaction) => Some(state.projection.put_hook_review(interaction)),
                Change::Remove(id) => state.projection.remove_hook_review(&id),
            };
            let Some(delta) = delta else {
                return;
            };
            state.log.record(vec![delta]);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: see [`crate::projection::Projection::readmit`]; publishes the queue when it changed. In the session's pump
    /// task ([`rust_cli_protocol_core::sessions::Bridged::run`]), like every other frame of the session.
    pub async fn readmit(&self, command: &str, admitted: &'static str) {
        let outgoing = {
            let mut state = self.state();
            let Some(delta) = state.projection.readmit(command, admitted) else {
                return;
            };
            state.log.record(vec![delta]);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: see [`crate::projection::Projection::auto_drain`].
    pub fn auto_drain(&self) -> bool {
        self.state().projection.auto_drain()
    }

    /// Fork: the workspace key the session is listed under (Node `record.workspace.workspaceKey`), the id of its
    /// sessions-index and workspace-config topics.
    pub fn listed_workspace(&self) -> &str {
        &self.workspace
    }

    /// Fork: the session's cwd (Node `record.workspace.workspacePath`): the execution worktree it runs in, else the
    /// root it was opened on. `workspace` is the listed key, which a worktree session shares with its project, so it
    /// is not the cwd.
    pub fn cwd(&self) -> String {
        self.state().worktree.execution.as_ref().map_or_else(
            || self.workspace.clone(),
            |execution| execution.path.clone(),
        )
    }

    /// Fork: a first submission is still preparing (accepted input that has not started; Node's lifecycle not ready),
    /// one of the busy facts of `session/releaseUnderDirectory`.
    pub fn preparing(&self) -> bool {
        self.state().preparation.is_some()
    }

    /// Fork: see [`crate::projection::Projection::has_queue`].
    pub fn has_queue(&self) -> bool {
        self.state().projection.has_queue()
    }

    /// Fork: a user stop held the queue: record the queue patch and send it.
    pub async fn hold_for_stop(&self) {
        let outgoing = {
            let mut state = self.state();
            let delta = state.projection.hold_for_stop();
            state.log.record(vec![delta]);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: `setAutoDrain` was accepted: record the queue patch and send it.
    pub async fn set_auto_drain(&self, auto_drain: bool) {
        let outgoing = {
            let mut state = self.state();
            let delta = state.projection.set_auto_drain(auto_drain);
            state.log.record(vec![delta]);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: a queued input's attachment refs changed; publishes the queue (see
    /// [`crate::projection::Projection::set_queued_attachments`]).
    pub async fn set_queued_attachments(&self, command: &str, attachments: Vec<serde_json::Value>) {
        let outgoing = {
            let mut state = self.state();
            if let Some(delta) = state
                .projection
                .set_queued_attachments(command, attachments)
            {
                state.log.record(vec![delta]);
            }
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: the kernel's subagent table changed: settle ended children and publish the `subagents` manifest
    /// (projection/subagent_rows.rs). In the session's pump task, so it is ordered with the session's events.
    pub async fn subagents_changed(&self) {
        let entries = match self.handle.subagents().await {
            Ok(entries) => entries,
            Err(error) => {
                tracing::debug!(event = "protocol.subagents.read_failed", error = %error, "reading the subagent table failed");
                return;
            }
        };
        let now = self.context.now();
        let (outgoing, mut spawned, plan) = {
            let mut state = self.state();
            // Fork: the child watches follow the table before the rows do: a parked agent's wake changes the table
            // but no row (crate::child_runs). A child session's own `Live` (a side tab) reports no telemetry.
            let plan = if state.telemetry.is_none() {
                crate::child_runs::Plan::default()
            } else {
                state.child_runs.table(&entries)
            };
            state.completed_activity.table(&entries);
            for entry in &entries {
                if entry.status == rust_cli_kernel_api::panels::SubagentStatus::Running {
                    state.settled_children.remove(entry.child.as_str());
                }
            }
            let deltas = state.projection.subagent_table(&entries, now);
            let spawned = if deltas.is_empty() {
                Vec::new()
            } else {
                state.log.record(deltas);
                let seq = state.log.seq();
                Self::subagent_facts(&mut state, "table-", seq, now)
            };
            (self.collect(&mut state), spawned, plan)
        };
        spawned.extend(plan.open);
        self.watch_children(spawned);
        self.write(outgoing).await;
        // A background agent of an off-peak run started, ended or woke: the run's work changed.
        self.refresh_off_peak_work().await;
    }

    /// Fork (slice 3 layer B): re-reads the work of the session's off-peak run (its background agents, their notices,
    /// the session's queue) and sends what the lifecycle says. Without an open run nothing is read.
    async fn refresh_off_peak_work(&self) {
        if !self.context.off_peak.has_open_run(self.session.as_str()) {
            return;
        }
        let notes = self
            .context
            .off_peak
            .refresh_work(self.session.as_str(), self.handle.as_ref())
            .await;
        for note in &notes {
            self.context
                .peer
                .notify(crate::off_peak_control::LIFECYCLE, note)
                .await;
        }
    }

    /// Fork (specs/fork-rust-completed-activity-count.md): the store reads of the success total's seed; the open sets
    /// them before it asks for the first seed.
    pub(crate) fn set_activity_queries(
        &self,
        queries: Arc<dyn rust_cli_kernel_api::store::StoreQueries>,
    ) {
        *self.activity_queries.lock_unpoisoned() = Some(queries);
    }

    /// Fork (specs/fork-rust-completed-activity-count.md, rule 2): read the full history and seed the success total.
    /// In the session's pump task, so no subagent table change or run delta lands between the read and the seed.
    ///
    /// `rewritten` is the read after a rebuild: the table entries of children the rewind cut are left out. The same
    /// read sets a cold session's Activity boundary when it has none (specs/fork-rust-activity-summary.md, rule 5).
    pub async fn seed_completed_activity(&self, rewritten: bool) {
        let Some(queries) = self.activity_queries.lock_unpoisoned().clone() else {
            return;
        };
        let session = rust_cli_kernel_api::ids::SessionId::new(self.session.as_str());
        let history = match self.handle.subagents().await {
            Ok(entries) => {
                let runs = self
                    .context
                    .dynamic_workflow_runs()
                    .map(|sessions| sessions.for_session(&session));
                crate::fork::completed_activity::read_seed(
                    queries.as_ref(),
                    &session,
                    &entries,
                    runs,
                    self.context.now(),
                    rewritten,
                )
                .await
            }
            Err(error) => {
                tracing::warn!(event = "protocol.activity_count.table_failed", error = %error, "reading the subagent table failed; the success total is unknown");
                None
            }
        };
        let outgoing = {
            let mut state = self.state();
            let (seed, facts, manifest) = match history {
                Some(history) => (
                    Some(history.seed),
                    Some((history.ended, history.run_times)),
                    Some(history.manifest),
                ),
                None => (None, None, None),
            };
            // Fork (specs/fork-rust-ended-subagent-previews.md): a cold open has no subagent rows, so the ended
            // previews of the persisted children seed the manifest (Node `seedSubagents`).
            if let Some((children, ended)) = manifest
                && let Some(manifest) = state.projection.seed_subagents(&children, ended)
            {
                state.log.record(vec![
                    json!({"op": "state.updated", "patch": {"subagents": manifest}}),
                ]);
            }
            state.completed_activity.seed(seed);
            if let Some((ended, _)) = &facts {
                state.settled_children = ended.iter().map(|item| item.child.clone()).collect();
            }
            if state.activity_summary.is_none()
                && let (Some(at), Some((ended, runs))) = (state.stored_input_at, facts)
            {
                let boundary = crate::fork::activity_summary::cold_dismissed(at, &ended, &runs);
                state.log.record(vec![
                    json!({"op": "state.updated", "patch": {"activitySummaryDismissed": &boundary}}),
                ]);
                state.activity_summary = Some(boundary);
            }
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    /// Fork: the first read of the kernel's subagent table after the open (crate::child_runs): agents that ended
    /// before it are only recorded, so a later change can tell a fast child that finished unread from them. In the
    /// session's pump task.
    pub async fn prime_child_runs(&self) {
        if self.state().telemetry.is_none() {
            return;
        }
        let entries = match self.handle.subagents().await {
            Ok(entries) => entries,
            Err(error) => {
                tracing::debug!(event = "protocol.subagents.read_failed", error = %error, "reading the subagent table failed");
                return;
            }
        };
        let plan = self.state().child_runs.prime(&entries);
        self.watch_children(plan.open);
    }

    /// Fork: re-read the kernel's background ledger and publish the running shell commands as
    /// `backgroundWorks` (projection/background_shells.rs). In the session's pump task.
    pub async fn shells_changed(&self) {
        let outgoing = {
            let deltas = self.shell_deltas().await;
            if deltas.is_empty() {
                return;
            }
            let mut state = self.state();
            state.log.record(deltas);
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }

    async fn shell_deltas(&self) -> Vec<Value> {
        let entries = match self.handle.background_tasks().await {
            Ok(entries) => entries,
            Err(error) => {
                tracing::debug!(event = "protocol.background.read_failed", error = %error, "reading the background tasks failed");
                return Vec::new();
            }
        };
        // Fork (9.52): the session's live workflow runs are background works too (Node's tracker entries for runs).
        let runs = match self.context.dynamic_workflow_runs() {
            Some(sessions) => match sessions
                .for_session(&rust_cli_kernel_api::ids::SessionId::new(
                    self.session.as_str(),
                ))
                .background_runs()
                .await
            {
                Ok(runs) => runs,
                // A failed read is not "no live runs": keep the last published list, as the ledger read above does.
                Err(error) => {
                    tracing::debug!(event = "protocol.background.runs_read_failed", error = %error.message, "reading the workflow runs failed");
                    return Vec::new();
                }
            },
            None => Vec::new(),
        };
        // Fork (specs/fork-rust-background-and-context-usage.md rule 4): the ledger lists running commands only; the
        // output tail of a command that just ended is read once, here, before the list keeps it as an ended work.
        let vanished = self.state().projection.vanished_shells(&entries);
        let mut ends = std::collections::HashMap::new();
        for id in vanished {
            let read = match self.handle.background_bash_output(&id).await {
                Ok(Some(rust_cli_kernel_api::panels::BashOutputRead::Window {
                    status,
                    text,
                    ..
                })) => crate::projection::ShellEnd {
                    status,
                    tail: Some(text),
                },
                _ => crate::projection::ShellEnd::default(),
            };
            ends.insert(id, read);
        }
        let now = self.context.now();
        self.state()
            .projection
            .background_table(&entries, &runs, &ends, now)
    }

    /// Fork: the watcher of the kernel's subagent table; it ends with this session.
    pub fn watch_subagents(&self, watcher: rust_cli_base::Task<()>) {
        if let Some(previous) = self.state().watcher.replace(watcher) {
            previous.abort();
        }
    }

    /// Fork (9.52): the watcher of the workflow run set; it ends with this session.
    pub fn watch_background_runs(&self, watcher: rust_cli_base::Task<()>) {
        if let Some(previous) = self.state().runs_watcher.replace(watcher) {
            previous.abort();
        }
    }

    /// 会话列表的当前行。
    pub fn summary(&self) -> Value {
        let state = self.state();
        self.summary_of(&state)
    }

    fn summary_of(&self, state: &State) -> Value {
        let reply = state.projection.last_reply();
        let mut row = Summary {
            session: &self.session,
            workspace: &self.workspace,
            title: state.projection.title(),
            title_source: state.projection.title_source(),
            phase: state.projection.phase(),
            created_at: self.created_at,
            activity_at: self.context.now(),
            last_reply: reply.as_deref(),
            permissions: state.projection.pending_permissions(),
        }
        .to_value();
        // Fork: the sidebar marks an incognito session; only the flag is projected (Node `incognito: true`).
        if self.incognito.get().is_some() {
            row["incognito"] = json!(true);
        }
        // Fork: the child is published before its forkAssistant ACK, so the Host must see its parent in this row to claim it
        // for the parent's project (specs/fork-task-index-cli-facts-admission.md rule 5).
        if let Some(parent) = &self.fork_parent {
            row["parentSessionId"] = json!(parent);
        }
        if let Some(preparation) = &state.preparation {
            row["submissionPreparation"] = preparation.clone();
            row["phase"] = json!("draft");
            row["sessionEnded"] = json!(false);
        }
        state.worktree.decorate_row(&mut row);
        // Fork (9.61): the sidebar's run line; the key is left out while the session has no run (Node).
        if let Some(activity) = state.workflow_runs.as_ref().and_then(|runs| {
            crate::fork::workflow_activity::activity(
                &runs.runs,
                &state.projection.background_works_value(),
            )
        }) {
            row["workflowActivity"] = activity;
        }
        row
    }

    /// Fork: the prepared worktree or the execution worktree changed (crate::worktree). Meta has no delta op, so
    /// every started subscription gets a fresh snapshot and the sessions-index row is published again. In the
    /// session's pump task.
    pub async fn set_worktree(&self, facts: crate::worktree::Facts) {
        let started = {
            let mut state = self.state();
            if state.worktree == facts {
                return;
            }
            state.worktree = facts;
            Self::restart_started(&mut state)
        };
        for subscription in started {
            self.start(&subscription, Purpose::Recovery).await;
        }
        self.publish_summary().await;
    }

    /// Fork: the current worktree facts.
    pub fn worktree(&self) -> crate::worktree::Facts {
        self.state().worktree.clone()
    }

    /// Every started subscription back to "no first frame yet"; the ids to start again.
    fn restart_started(state: &mut State) -> Vec<String> {
        // The ids are collected first: restarting needs `state.log` mutably.
        #[allow(clippy::needless_collect)]
        let ids: Vec<String> = state
            .log
            .subscribers()
            .iter()
            .map(|subscriber| subscriber.subscription.clone())
            .collect();
        ids.into_iter().filter(|id| state.log.restart(id)).collect()
    }

    /// Fork: set the `submissionPreparation` the snapshot and the sessions-index row carry. Called before the
    /// first subscription starts (reservation or cold open), so no frame needs resending.
    pub fn set_preparation(&self, preparation: Option<Value>) {
        self.state().preparation = preparation;
    }

    /// Fork: the first submission was admitted. Meta has no delta op, so every started subscription gets a fresh
    /// snapshot without `submissionPreparation`, and the sessions-index row drops it. In the session's pump task.
    pub async fn complete_preparation(&self) {
        let started: Vec<String> = {
            let mut state = self.state();
            if state.preparation.take().is_none() {
                return;
            }
            // The ids are collected first: restarting needs `state.log` mutably.
            #[allow(clippy::needless_collect)]
            let ids: Vec<String> = state
                .log
                .subscribers()
                .iter()
                .map(|subscriber| subscriber.subscription.clone())
                .collect();
            ids.into_iter().filter(|id| state.log.restart(id)).collect()
        };
        for subscription in started {
            self.start(&subscription, Purpose::Recovery).await;
        }
        self.publish_summary().await;
    }

    /// Fork: the history was rewritten (rewind, edit, retry). Like the TUI, the projection is rebuilt from a fresh
    /// view; every started subscription gets a new snapshot, and events already in that view are skipped. In the
    /// session's pump task, so no event of this session is projected meanwhile.
    async fn rebuild(&self) {
        let view = match self.handle.view().await {
            Ok(view) => view,
            Err(error) => {
                tracing::warn!(event = "protocol.projection.rebuild_failed", error = %error, "reading the rewritten session failed");
                self.rebuilds.send_modify(|count| *count += 1);
                return;
            }
        };
        let started: Vec<String> = {
            let mut state = self.state();
            state.projection = state.projection.rebuilt(&view);
            state.skip_through = view.last_seq;
            // The ids are collected first: restarting needs `state.log` mutably.
            #[allow(clippy::needless_collect)]
            let ids: Vec<String> = state
                .log
                .subscribers()
                .iter()
                .map(|subscriber| subscriber.subscription.clone())
                .collect();
            ids.into_iter().filter(|id| state.log.restart(id)).collect()
        };
        for subscription in started {
            self.start(&subscription, Purpose::Recovery).await;
        }
        self.publish_summary().await;
        // Fork: the rebuilt projection starts without background works; re-read both tables.
        self.subagents_changed().await;
        self.shells_changed().await;
        // Fork: a rewind cuts children from the active branch; the success total is read again.
        self.seed_completed_activity(true).await;
        self.rebuilds.send_modify(|count| *count += 1);
    }

    /// 待发的增量与变了的会话列表行（阶段、标题、待回答的询问或预览变了才发，活动时间不算）。
    fn collect(&self, state: &mut State) -> Outgoing {
        release_running_activity(state);
        publish_completed_activity(state);
        let frames = state
            .log
            .flush()
            .into_iter()
            .map(|batch| {
                (
                    batch.subscription,
                    (batch.from, batch.to),
                    json!({"kind": "deltas", "deltas": batch.deltas}),
                )
            })
            .collect();
        let facts = std::mem::take(&mut state.facts);
        let metrics = std::mem::take(&mut state.metrics);
        let plugin_ui = std::mem::take(&mut state.plugin_ui);
        let row = self.summary_of(state);
        let mut comparable = row.clone();
        comparable["lastActivityAt"] = json!(0);
        let summary = (state.summary.as_ref() != Some(&comparable)).then(|| {
            state.summary = Some(comparable);
            row
        });
        Outgoing {
            frames,
            summary,
            facts,
            metrics,
            plugin_ui,
        }
    }

    async fn write(&self, outgoing: Outgoing) {
        let topic = self.topic();
        for params in outgoing.plugin_ui {
            self.context
                .peer
                .notify(crate::fork::plugin_ui_result::METHOD, &params)
                .await;
        }
        for (subscription, range, payload) in outgoing.frames {
            self.context
                .frame(&topic, &subscription, range, payload, Purpose::Online)
                .await;
        }
        if let Some(row) = outgoing.summary
            && self.indexed
        {
            if self.still_draft().await {
                // Published again once the draft has its row, even if the summary is unchanged by then.
                self.state().summary = None;
            } else {
                self.topics.upsert(&self.workspace, row);
            }
        }
        // Fork (specs/fork-rust-project-memory.md, slice 1): the session's frozen Host memory switch rides on every fact.
        let (mut facts, mut metrics) = (outgoing.facts, outgoing.metrics);
        crate::host_memory::stamp_facts(&self.context, &self.session, &mut facts);
        crate::host_memory::stamp_facts(&self.context, &self.session, &mut metrics);
        for fact in facts {
            self.context
                .peer
                .notify(crate::telemetry::fact_method(&fact), &fact)
                .await;
        }
        for metric in metrics {
            self.context
                .peer
                .notify(crate::telemetry::METRICS, &metric)
                .await;
        }
    }

    /// 把当前的会话列表行发出去（建会话之后，列表马上看得到）。在会话的泵任务里调用。
    pub async fn publish_summary(&self) {
        let outgoing = {
            let mut state = self.state();
            self.collect(&mut state)
        };
        self.write(outgoing).await;
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // Fork (D2): the session's screenshot port and any candidate it still holds go with it.
        rust_cli_kernel_api::browser_turn::unbind(&self.session, self.screenshot_binding);
        rust_cli_kernel_api::browser_turn::forget_session(&self.session);
        for (_, task) in self.state().watches.drain() {
            task.abort();
        }
        if let Some(watcher) = self.state().watcher.take() {
            watcher.abort();
        }
        // Fork (9.52): the run-set watcher parks on the server-scoped change channel, so it must end with the session.
        if let Some(watcher) = self.state().runs_watcher.take() {
            watcher.abort();
        }
    }
}

/// Fork (9.62, DWP-02): a cold open's `workflowRuns`, replayed from the journal (Node `replayDynamicWorkflowRunEvents`),
/// folded in the session's pump like any run delta, so the snapshot and the subscribers see the runs of an earlier
/// process. A failed replay is logged and leaves the runs as they are: the observation surface never fails an open.
pub(crate) async fn seed_workflow_runs(
    port: std::sync::Arc<dyn rust_cli_kernel_api::workflow_run::DynamicWorkflowRunPort>,
    live: std::sync::Weak<rust_cli_protocol_core::sessions::Bridged<Live>>,
) {
    let deltas = match port.replay_progress_for_session().await {
        Ok(deltas) => deltas,
        Err(error) => {
            tracing::warn!(event = "protocol.workflow_runs.replay_failed", error = %error.message, "the session's workflow runs were not replayed");
            return;
        }
    };
    if deltas.is_empty() {
        return;
    }
    let Some(bridged) = live.upgrade() else {
        return;
    };
    let sink = bridged.sink.clone();
    bridged.run(Box::pin(async move {
        sink.workflow_runs_changed(deltas).await;
    }));
}

/// Fork (9.52): a run started or settled on its own changes the session's background works; re-read them, as
/// `watch_subagents` re-reads the subagent table. Ends when the run service or the session is gone.
pub(crate) async fn watch_background_runs(
    mut changes: tokio::sync::watch::Receiver<u64>,
    live: std::sync::Weak<rust_cli_protocol_core::sessions::Bridged<Live>>,
) {
    while changes.changed().await.is_ok() {
        let Some(bridged) = live.upgrade() else {
            return;
        };
        let sink = bridged.sink.clone();
        bridged.run(Box::pin(async move { sink.shells_changed().await }));
    }
}

/// Fork: forwards the kernel's subagent table changes to the session's pump task while the session is open.
pub(crate) async fn watch_subagents(
    mut changes: futures_util::stream::BoxStream<'static, ()>,
    live: std::sync::Weak<rust_cli_protocol_core::sessions::Bridged<Live>>,
) {
    use futures_util::StreamExt;
    while changes.next().await.is_some() {
        let Some(bridged) = live.upgrade() else {
            return;
        };
        let sink = bridged.sink.clone();
        bridged.run(Box::pin(async move { sink.subagents_changed().await }));
    }
}

/// Fork: watch `watch` on a subagent child's run feed: forwards the feed's items to the parent's telemetry
/// (`Live::child_event`, crate::child_runs), in the parent's pump task so the child's facts follow the parent's
/// `spawned`. Ends after a run's `Finished`, when the feed ends (forwarded as `None`), when there is no run to read
/// for a child that did not look alive, or when the parent closes.
pub(crate) async fn read_child_run(
    feed: rust_cli_kernel_api::agents::ChildLiveFeed,
    child: String,
    watch: u64,
    alive: bool,
    live: std::sync::Weak<rust_cli_protocol_core::sessions::Bridged<Live>>,
) {
    use futures_util::StreamExt;
    use rust_cli_kernel_api::agents::ChildLive;
    let forward = |replayed: bool, item: Option<ChildLive>| {
        let Some(bridged) = live.upgrade() else {
            return false;
        };
        let sink = bridged.sink.clone();
        let child = child.clone();
        bridged.run(Box::pin(async move {
            sink.child_event(&child, watch, replayed, item).await;
        }));
        true
    };
    let has_run = matches!(feed.replay.first(), Some(ChildLive::Started { .. }));
    for item in feed.replay {
        let finished = matches!(item, ChildLive::Finished(_));
        if !forward(true, Some(item)) || finished {
            return;
        }
    }
    if !has_run && !alive {
        forward(false, None);
        return;
    }
    let mut events = feed.live;
    while let Some(item) = events.next().await {
        let finished = matches!(item, ChildLive::Finished(_));
        if !forward(false, Some(item)) || finished {
            return;
        }
    }
    forward(false, None);
}

#[async_trait]
impl SessionSink for Live {
    async fn event(&self, event: SequencedEvent) {
        if event.seq <= self.state().skip_through {
            return;
        }
        if matches!(event.event, KernelEvent::HistoryRewritten { .. }) {
            self.rebuild().await;
            return;
        }
        let now = self.context.now();
        // Fork (9.67, divergence 931): a hub launch record opens its control-only turn as `running` and publishes that
        // summary before the record's rows end it, as Node's `TurnStarted` and `TurnComplete` are two events. Applied
        // together, the two phases would coalesce into one `completedSuccess` summary, and the task-index syncer would
        // never see the `running` one that mirrors the row and broadcasts `task_created`.
        let opened = {
            let mut state = self.state();
            let deltas = state.projection.begin_launch_turn(&event.event);
            (!deltas.is_empty()).then(|| {
                state.log.record(deltas);
                self.collect(&mut state)
            })
        };
        if let Some(outgoing) = opened {
            self.write(outgoing).await;
        }
        let mut state = self.state();
        // Fork: a Bash result (a command went to the background), a background notification (one ended) or a
        // turn end can change the background ledger.
        if matches!(
            event.event,
            KernelEvent::ToolDone { .. }
                | KernelEvent::BackgroundWork { .. }
                | KernelEvent::TurnFinished { .. }
        ) {
            state.shells_dirty = true;
        }
        let mut deltas = state.projection.apply(&event, now);
        if crate::fork::activity_summary::is_new_real_input(&deltas) {
            let boundary = activity_boundary(&state, now);
            deltas.push(
                json!({"op": "state.updated", "patch": {"activitySummaryDismissed": &boundary}}),
            );
            state.activity_summary = Some(boundary);
        }
        state.log.record(deltas);
        // Fork (specs/fork-rust-plugin-ui-tool-result.md): a live MCP UI tool result opens its panel on the host. A
        // subagent's child session reports nothing here, as for the telemetry facts.
        if let KernelEvent::ToolDone { tool_use, .. } = &event.event
            && state.telemetry.is_some()
            && let Some(params) = state
                .projection
                .tool_card_of(tool_use.as_str())
                .and_then(|row| crate::fork::plugin_ui_result::of_row(self.session.as_str(), row))
        {
            state.plugin_ui.push(params);
        }
        // Fork (9.44, closes 412): the session's blocked-run reminder clock follows its turn edges (Node
        // `noteWorkflowReminderTurn`). Only the edges this stream sees: a session with no open stream sends none.
        if let Some(reminders) = self.context.workflow_reminders() {
            match &event.event {
                KernelEvent::TurnStarted { .. } => reminders.turn_started(self.session.as_str()),
                KernelEvent::TurnFinished { .. } => reminders.turn_finished(self.session.as_str()),
                _ => {}
            }
        }
        // Fork (slice 3 layer B): the off-peak run follows its own turn's start and end (Node `prepareOffPeakTurn`).
        let lifecycle = match &event.event {
            KernelEvent::TurnStarted { turn, command } => {
                self.context.off_peak.turn_started(
                    self.session.as_str(),
                    turn.as_str(),
                    command
                        .as_ref()
                        .map(rust_cli_kernel_api::ids::CommandId::as_str),
                );
                Vec::new()
            }
            KernelEvent::TurnFinished { turn, outcome, .. } => {
                self.context
                    .off_peak
                    .turn_finished(self.session.as_str(), turn.as_str(), outcome)
            }
            _ => Vec::new(),
        };
        for note in &lifecycle {
            self.context
                .peer
                .try_notify(crate::off_peak_control::LIFECYCLE, note);
        }
        // A turn edge changes what the open run is waiting for (its own end, a notification turn, a queued input): the
        // work is read once the event batch is flushed, when the session's answers are current.
        // A background command's notice reaching the session is one more: the command is no longer running, its notice is
        // waiting (`off_peak_shells.rs`).
        if matches!(
            event.event,
            KernelEvent::TurnStarted { .. }
                | KernelEvent::TurnFinished { .. }
                | KernelEvent::BackgroundWork { .. }
        ) && self.context.off_peak.has_open_run(self.session.as_str())
        {
            state.off_peak_dirty = true;
        }
        // F4b: the helper's broker runs turnEnded once per finished turn, after the turn's own calls answered.
        if let KernelEvent::TurnFinished { turn, outcome, .. } = &event.event
            && let Some(helper) = self.context.node_helper()
        {
            // A failed turn is not a completed one: the helper's wire reason must not read as success.
            let reason = match outcome {
                TurnOutcome::Interrupted => "interrupted",
                TurnOutcome::Failed { .. } => "failed",
                _ => "completed",
            };
            helper.turn_ended(&self.session, turn.as_str(), reason);
        }
        let provider = provider_of(&state.projection);
        // The automation the Host sent with the input this turn starts (remembered by sendText, the only writer).
        let automation = match &event.event {
            KernelEvent::TurnStarted {
                command: Some(command),
                ..
            } => state.projection.input_automation(command.as_str()),
            _ => None,
        };
        // The admitted delivery of the input a started turn runs; a promoted item keeps the one it was queued with.
        let admitted = match &event.event {
            KernelEvent::TurnStarted {
                command: Some(command),
                ..
            } => {
                let source = state.projection.promoted_source(command.as_str());
                state
                    .projection
                    .input_admitted(source.as_deref().unwrap_or(command.as_str()))
            }
            _ => None,
        };
        // A promoted queue item's turn is the queued item's own command for the Host's telemetry.
        let promoted = match &event.event {
            KernelEvent::TurnStarted {
                command: Some(command),
                ..
            } => state
                .projection
                .promoted_source(command.as_str())
                .map(|source| (command.as_str().to_owned(), source)),
            _ => None,
        };
        if let Some(telemetry) = &mut state.telemetry {
            if let Some((fresh, source)) = &promoted {
                telemetry.alias_command(fresh, source);
            }
            let at = Observed {
                scope: "",
                seq: event.seq,
                now,
                provider: &provider,
                automation: automation.as_deref(),
            };
            let facts = telemetry.observe(&event.event, &at);
            let admission = match &event.event {
                KernelEvent::TurnStarted {
                    command: Some(_), ..
                } => telemetry.turn_admission(&at, admitted),
                _ => None,
            };
            // The metrics notification is its own method, not a fact: it goes out with the write.
            let metric = match &event.event {
                KernelEvent::ModelRequestCompleted { call } => {
                    Some(telemetry.model_request_metrics(call, &at))
                }
                _ => None,
            };
            // `session/debug`: the same completed request, and the retry and stall notices of the request in flight,
            // recorded in the same step (one writer). The turn and command are the telemetry's.
            let trace = telemetry.turn_id().unwrap_or_default().to_owned();
            let command = telemetry.command_id().map(str::to_owned);
            let query = match &event.event {
                KernelEvent::ModelRequestCompleted { call } => {
                    telemetry.query_id(call).map(str::to_owned)
                }
                _ => None,
            };
            match &event.event {
                KernelEvent::ModelRequestCompleted { call } => state.debug.observe(
                    call,
                    &crate::session_debug::Moment {
                        trace_id: &trace,
                        query_id: query.as_deref(),
                    },
                ),
                KernelEvent::ModelNotice { notice } => state.debug.notice(
                    notice,
                    &crate::session_debug::Identity {
                        trace_id: &trace,
                        query_id: command.as_deref(),
                        provider: &provider.provider,
                        model: &provider.model,
                        source: "main_turn",
                        now_ms: now,
                    },
                ),
                _ => {}
            }
            state.facts.extend(facts);
            state.metrics.extend(metric);
            // Queued right after the turn's facts, in the facts channel: the Host engine reports `message_completion`
            // on `turn.terminal`, so the admission must not trail a terminal of the same write.
            state.facts.extend(admission);
        }
        let spawned = Self::subagent_facts(&mut state, "", event.seq, now);
        drop(state);
        self.watch_children(spawned);
    }

    async fn flush(&self) {
        let refresh = std::mem::take(&mut self.state().shells_dirty);
        if refresh {
            let deltas = self.shell_deltas().await;
            self.state().log.record(deltas);
        }
        let outgoing = {
            let mut state = self.state();
            self.collect(&mut state)
        };
        self.write(outgoing).await;
        let off_peak = std::mem::take(&mut self.state().off_peak_dirty);
        if off_peak {
            self.refresh_off_peak_work().await;
        }
    }
}

/// The session's snapshot at `seq`. Fork (9.61): it carries the session's `workflowRuns` as folded from the run deltas,
/// so a subscriber that missed them (a renderer reload) still sees the runs (Node's cold snapshot carries the key).
fn snapshot_of(state: &State, seq: u64) -> Value {
    let mut snapshot = state.projection.snapshot(seq, state.log.epoch());
    if let Some(runs) = &state.workflow_runs {
        snapshot["workflowRuns"] = runs.to_value();
    }
    if let Some(boundary) = &state.activity_summary {
        snapshot["activitySummaryDismissed"] = boundary.clone();
    }
    // Fork (specs/fork-rust-completed-activity-count.md): always present; null while the full history is unknown.
    snapshot["completedActivityCount"] = json!(state.completed_activity.count());
    snapshot
}

/// Fork (specs/fork-rust-activity-summary.md rule 2): the boundary over what the session shows at `at`.
fn activity_boundary(state: &State, at: u64) -> Value {
    let works = state.projection.boundary_works_value();
    let subagents = state.projection.subagents_value();
    let runs = state
        .workflow_runs
        .as_ref()
        .map_or(&[][..], |runs| runs.runs.as_slice());
    crate::fork::activity_summary::dismissed(
        at,
        &crate::fork::activity_summary::Facts {
            works: &works,
            subagents: &subagents,
            runs,
        },
    )
}

/// Fork (specs/fork-rust-activity-summary.md rule 3): before every write, the boundary drops the ids that run again,
/// whichever path (event, ledger re-read, run delta, subagent table) started them.
fn release_running_activity(state: &mut State) {
    let Some(boundary) = &state.activity_summary else {
        return;
    };
    let works = state.projection.background_works_value();
    let mut subagents = state.projection.subagents_value();
    if let Some(running) = subagents.get_mut("running").and_then(Value::as_array_mut) {
        running.retain(|child| {
            !child["childSessionId"]
                .as_str()
                .is_some_and(|id| state.settled_children.contains(id))
        });
    }
    let runs = state
        .workflow_runs
        .as_ref()
        .map_or(&[][..], |runs| runs.runs.as_slice());
    let Some(next) = crate::fork::activity_summary::without_running(
        boundary,
        &crate::fork::activity_summary::Facts {
            works: &works,
            subagents: &subagents,
            runs,
        },
    ) else {
        return;
    };
    state.log.record(vec![
        json!({"op": "state.updated", "patch": {"activitySummaryDismissed": &next}}),
    ]);
    state.activity_summary = Some(next);
}

/// Fork (specs/fork-rust-completed-activity-count.md, "Delivery"): the total goes out in the frame of the change that
/// moved it, only when it differs from the last value sent.
fn publish_completed_activity(state: &mut State) {
    let count = state.completed_activity.count();
    if count == state.completed_sent {
        return;
    }
    state.completed_sent = count;
    state.log.record(vec![
        json!({"op": "state.updated", "patch": {"completedActivityCount": count}}),
    ]);
}

#[cfg(test)]
#[path = "live_launch_tests.rs"]
mod launch_tests;

#[cfg(test)]
#[path = "live_plugin_ui_tests.rs"]
mod plugin_ui_tests;
