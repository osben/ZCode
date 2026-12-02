//! Fork: the stable fork boundary of a completed turn (specs/fork-rust-notice-steer-fork-boundary.md).
//!
//! Node writes it on the final assistant of every successful turn (`persistStableForkCompletionBoundary`,
//! `stable-fork-boundary.ts`, called from `turn.ts` before TurnComplete is published): the raw message ids of the turn
//! segment (`orderedMessageIds`), the assistant it ends on (`boundaryMessageId`), the turn's model rounds
//! (`historyRoundCount`) and the goal at that point (`goalBoundary`). The first fork of a turn adds `productTurnId`
//! to the same anchor (`stable-fork-target.ts`, `persistResolvedAnchor`); [`backfill_product_turn`] does that here.
use rusqlite::Connection;
use rust_cli_kernel_api::store::StoreError;
use serde_json::{Map, Value, json};

use crate::OrStorage;
use crate::facts::Commit;
use crate::repo::entries;
use crate::repo::messages::{self, WithParts};
use crate::repo::sessions::{self, Target};
use crate::repo::usage;

const VERIFICATION_ENTRY: &str = "target_completion_verification";

fn text<'a>(record: &'a WithParts, path: &[&str]) -> Option<&'a str> {
    path.iter()
        .try_fold(&record.info, |value, key| value.get(*key))
        .and_then(Value::as_str)
}

fn is_user(record: &WithParts) -> bool {
    text(record, &["role"]) == Some("user")
}

/// The completed assistant a turn can be forked at: not an error, not a placeholder the pane hides.
fn is_boundary_candidate(record: &WithParts) -> bool {
    text(record, &["role"]) == Some("assistant")
        && record.info.get("error").is_none_or(Value::is_null)
        && record.info["time"]["completed"].is_number()
        && text(record, &["semantics", "kind"]) == Some("assistant_response")
        && text(record, &["semantics", "uiVisibility"]) != Some("hidden")
}

/// A message that opens a product turn: a real user input, or a background notice that began a turn on its own.
fn is_idle_notice(record: &WithParts) -> bool {
    is_user(record)
        && text(record, &["source"]) == Some(rust_cli_node_records::notices::BACKGROUND_TASK_SOURCE)
        && text(record, &["metadata", "inputPresentation"])
            == Some(crate::notices::IDLE_PRESENTATION)
}

fn opens_turn(record: &WithParts) -> bool {
    let real = is_user(record) && text(record, &["semantics", "origin"]) == Some("real_user");
    real || is_idle_notice(record)
}

/// A typed steer taken into the running turn (a `queued_command` attachment of mode `prompt`). Node moves the turn's
/// start to the latest drained guide (`turn-guide-drain.ts`: `currentUserMessageId = latestMessageId`); a background
/// notice does not move it.
fn is_typed_steer(record: &WithParts) -> bool {
    is_user(record)
        && text(record, &["metadata", "source"])
            == Some(rust_cli_kernel_api::hooks::queued_command::SOURCE)
        && record.parts.first().and_then(|part| {
            part["metadata"][rust_cli_node_records::records::RUST_CLI]["data"]
                [rust_cli_kernel_api::hooks::queued_command::MODE_KEY]
                .as_str()
        }) == Some(rust_cli_kernel_api::hooks::queued_command::PROMPT_MODE)
}

/// The turn that ends on `boundary`: the index of the message that opens its product turn and the index it starts the
/// raw segment at (a drained typed steer moves the start forward, not the product turn).
struct Segment {
    opener: usize,
    start: usize,
}

fn segment(records: &[WithParts], boundary: usize) -> Option<Segment> {
    let mut steer = None;
    for index in (0..boundary).rev() {
        let record = &records[index];
        if opens_turn(record) {
            // Consecutive notices opened one run: the first of them is the product turn.
            let mut opener = index;
            while opener > 0 && is_idle_notice(&records[opener - 1]) && is_idle_notice(record) {
                opener -= 1;
            }
            return Some(Segment {
                opener,
                start: steer.unwrap_or(opener),
            });
        }
        // An earlier turn's boundary: this turn has no opener this store can tell (a run a scheduled task opened).
        if is_boundary_candidate(record) && record.info["anchor"]["boundaryMessageId"].is_string() {
            return None;
        }
        if steer.is_none() && is_typed_steer(record) {
            steer = Some(index);
        }
    }
    None
}

/// `SessionGoal` of Node's `goalBoundary` snapshot: the active-run fields are cleared, as `stableGoalSnapshot` does.
fn goal_snapshot(session: &str, target: &Target) -> Value {
    json!({
        "sessionID": session,
        "targetID": target.target_id,
        "objective": target.objective,
        "summaryTitle": target.summary_title,
        "status": target.status,
        "tokenBudget": target.token_budget,
        "tokensUsed": target.tokens_used,
        "timeUsedSeconds": target.time_used_seconds,
        "activeInputId": null,
        "activeRunStartedAtMs": null,
        "activeRunLastSeenAtMs": null,
        "time": {"created": target.time_created, "updated": target.time_updated},
    })
}

fn goal_boundary(
    conn: &Connection,
    session: &str,
    prefix: &[WithParts],
    now: i64,
) -> Result<Value, StoreError> {
    let Some(stored) = sessions::stored_target(conn, session).storage()? else {
        return Ok(json!({"kind": "none"}));
    };
    // Node settles the running stretch (`finishTargetRun`, `accountTargetTurnCompletion`) before the snapshot, so the
    // snapshot's time includes the stretch up to the completion; its active-run fields are cleared after that.
    let mut target = stored.target;
    if let Some((started, _)) = stored.active_run {
        target.time_used_seconds += now.saturating_sub(started).max(0) / 1000;
    }
    let ids: std::collections::HashSet<&str> = prefix.iter().map(WithParts::id).collect();
    let verification: Vec<Value> = entries::list(conn, session, Some(VERIFICATION_ENTRY))
        .storage()?
        .into_iter()
        .filter(|entry| {
            let payload = &entry.data["payload"];
            payload["targetId"] == target.target_id.as_str()
                && payload["anchorAssistantMessageId"]
                    .as_str()
                    .is_none_or(|id| ids.contains(id))
        })
        .map(|entry| Value::from(entry.id))
        .collect();
    Ok(
        json!({"kind": "snapshot", "target": goal_snapshot(session, &target),
        "verificationEntryIds": verification}),
    )
}

/// The messages of the conversation: a rewind keeps the rows past its cursor and excludes them through
/// `session.revert`, and a fork copies the same branch (Node `forkSourceMessagesForSession`).
pub(crate) fn active_branch(
    conn: &Connection,
    session: &str,
    records: Vec<WithParts>,
) -> Result<Vec<WithParts>, StoreError> {
    let revert = sessions::fork_parent(conn, session)
        .storage()?
        .and_then(|parent| parent.revert);
    let branch = rust_cli_node_records::branch::Branch::from_revert(revert.as_ref());
    Ok(rust_cli_node_records::branch::select_branch(
        records.iter().map(std::borrow::Cow::Borrowed).collect(),
        &branch,
    )
    .into_iter()
    .map(std::borrow::Cow::into_owned)
    .collect())
}

/// [`write`] as an observation (the usage rule, usage.md §2.5): a failed write rolls back only itself and is logged, so
/// the turn's `lastOutcome` and usage row still commit. The fork then resolves the segment the way it does for a
/// session that never had the anchor.
pub(crate) fn observe(ctx: &Commit<'_>) -> Result<(), StoreError> {
    usage::savepoint(ctx.conn).storage()?;
    let Err(error) = write(ctx) else {
        return usage::release(ctx.conn).storage();
    };
    if usage::roll_back(ctx.conn).is_err() {
        return Err(error);
    }
    tracing::warn!(session = %ctx.session, reason = %error, "the fork boundary of the turn was not stored");
    Ok(())
}

/// Writes the boundary anchor on the final assistant of the turn that just completed. Nothing is written when the
/// store cannot tell the turn's segment exactly (Node does the same: a fake anchor is worse than none).
fn write(ctx: &Commit<'_>) -> Result<(), StoreError> {
    let records = active_branch(
        ctx.conn,
        ctx.session,
        messages::messages(ctx.conn, ctx.session).storage()?,
    )?;
    let Some(boundary) = records.iter().rposition(is_boundary_candidate) else {
        return Ok(());
    };
    // The last user input has no reply (a hook blocked it): the last assistant belongs to an earlier turn.
    if records[boundary + 1..].iter().any(opens_turn) {
        return Ok(());
    }
    let Some(Segment { opener, start }) = segment(&records, boundary) else {
        return Ok(());
    };
    let mut anchor = match records[boundary].info.get("anchor") {
        Some(Value::Object(existing)) => existing.clone(),
        _ => Map::new(),
    };
    if let Some(turn) = ctx.turn.and_then(|anchor| anchor.turn.as_ref()) {
        anchor.insert("turnId".into(), turn.as_str().into());
    }
    // Node counts the assistant entries the turn wrote to its model history.
    let rounds = records[opener..=boundary]
        .iter()
        .filter(|record| is_boundary_candidate(record))
        .count();
    anchor.insert("historyRoundCount".into(), rounds.into());
    anchor.insert(
        "orderedMessageIds".into(),
        records[start..=boundary]
            .iter()
            .map(WithParts::id)
            .collect::<Vec<_>>()
            .into(),
    );
    anchor.insert("boundaryMessageId".into(), records[boundary].id().into());
    anchor.insert(
        "goalBoundary".into(),
        goal_boundary(ctx.conn, ctx.session, &records[..=boundary], ctx.now as i64)?,
    );
    let mut info = records[boundary].info.clone();
    info["anchor"] = Value::Object(anchor);
    messages::save_message(ctx.conn, &info, ctx.now as i64).storage()
}

/// Node `persistResolvedAnchor` on the first fork of a turn: the product turn id joins the boundary anchor. It is the
/// message that opened the product turn (Node projection: "a new turn with a persisted message has its message id as
/// productTurnId", `product-projection.ts` `getMessageIdsForTurnRow`; `promotedUserMessageId` of a queued turn). A
/// boundary that already has one is not written again, so later forks leave the parent rows as they are.
pub(crate) fn backfill_product_turn(
    conn: &Connection,
    records: &[WithParts],
    through: &str,
    now: i64,
) -> Result<bool, StoreError> {
    let Some(boundary) = records.iter().position(|record| record.id() == through) else {
        return Ok(false);
    };
    let anchor = &records[boundary].info["anchor"];
    if anchor["productTurnId"].is_string()
        || anchor["boundaryMessageId"].as_str() != Some(through)
        || !is_boundary_candidate(&records[boundary])
    {
        return Ok(false);
    }
    let Some(Segment { opener, .. }) = segment(records, boundary) else {
        return Ok(false);
    };
    let mut info = records[boundary].info.clone();
    info["anchor"]["productTurnId"] = records[opener].id().into();
    messages::save_message(conn, &info, now).storage()?;
    Ok(true)
}

#[cfg(test)]
#[path = "fork_boundary_tests.rs"]
mod tests;
