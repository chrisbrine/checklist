//! Scoped wait-notice preparation, deduplication, and staleness verification (CL-652).

mod db;
mod dispatch;
mod format;
mod store;

pub use db::PlannedDestination;
pub use dispatch::{
    DispatchCounts, build_dispatch_receipt, build_send_args, format_send_response,
    select_destinations,
};
pub use format::{NoticeActor, parse_body_overrides, parse_destination_filter};
pub use store::{
    VerifiedPlan, load_verified_plan, owner_proof_identity, recheck_destinations, record_dispatch,
};

use checklist_domain::identity::Digest;
use checklist_store_projects::{Fault, waits::load_waits_for_target};
use db::{load_source_meta, resolve_destination_live};
use format::{
    DestinationGroup, group_waits_by_destination, parse_prepare_input, synthesis_summary,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};
use store::{load_existing_dispatches, save_notice_plan};

pub const WAIT_NOTICE_PLAN_FAMILY: &str = "wait_notice_plan";
pub const WAIT_NOTICE_DISPATCH_FAMILY: &str = "wait_notice_dispatch";

/// Prepare one scoped notice per affected waiting ticket or exact-session waiter.
/// Sends nothing, creates no claims or completions, and starts no turns.
pub async fn prepare(
    db: &mut PgConnection,
    project: &str,
    actor: &NoticeActor<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    let input = parse_prepare_input(args)?;
    let source = load_source_meta(db, project, input.source_kind, &input.source_id).await?;
    let summary = input
        .result_summary
        .clone()
        .unwrap_or_else(|| synthesis_summary(&source, input.event_kind));
    let event_id = event_identity(&source, &input)?;
    let event_key = compute_event_key(project, &source, input.event_kind, &event_id)?;
    let all_waits = load_waits_for_target(db, project, &source.id, !input.wait_ids.is_empty()).await?;
    let (active_waits, mut unresolved) = select_waits(all_waits, &input.wait_ids)?;
    let groups = group_waits_by_destination(&active_waits);
    let mut planned = Vec::new();
    for group in groups {
        evaluate_group(
            db,
            (project, actor.session),
            (&source, &input, &summary, &event_key),
            group,
            (&mut planned, &mut unresolved),
        )
        .await?;
    }
    let existing = prior_receipts(db, project, &event_key, &mut planned).await?;
    let (plan_id, plan_digest, expires_at) = save_notice_plan(
        db,
        (project, actor),
        (&source, input.event_kind, &event_id, &event_key, &summary, &input.evidence_refs),
        (&planned, &unresolved),
    )
    .await?;
    Ok(build_prepare_response(
        project,
        (&plan_id, &plan_digest, expires_at),
        (&source, input.event_kind, &event_id, &event_key, &summary, &input.evidence_refs),
        (&planned, &existing, &unresolved),
    ))
}

async fn prior_receipts(
    db: &mut PgConnection,
    project: &str,
    event_key: &str,
    planned: &mut [PlannedDestination],
) -> Result<BTreeMap<String, Value>, Fault> {
    let dedup_keys: Vec<String> = planned.iter().map(|p| p.dedup_key.clone()).collect();
    let mut existing = load_existing_dispatches(db, project, &dedup_keys).await?;
    let changes = changed_recipient_keys(project, event_key, planned, &existing)?;
    existing.extend(load_existing_dispatches(db, project, &changes).await?);
    Ok(existing)
}

fn event_identity(source: &db::SourceMeta, input: &format::PrepareInput) -> Result<String, Fault> {
    if let Some(id) = &input.event_id {
        return Ok(id.clone());
    }
    // Stable evidence identifies a retry across unrelated source edits. Without
    // evidence retain the revision fence so two distinct changes are never muted.
    if input.evidence_refs.iter().any(|r| r["id"].is_string() || r["sha256"].is_string()) {
        let payload = json!([source.status_name, input.result_summary, input.next_step, input.evidence_refs]);
        return Ok(format!("evidence:{}", Digest::canonical(&payload)?));
    }
    Ok(format!("{}:rev:{}:{}", source.id, source.revision, input.event_kind))
}

fn select_waits(
    waits: Vec<Value>,
    requested_ids: &[String],
) -> Result<(Vec<Value>, Vec<Value>), Fault> {
    if requested_ids.is_empty() {
        return Ok((waits, Vec::new()));
    }
    let mut by_id: BTreeMap<String, Value> = waits
        .into_iter()
        .filter_map(|w| Some((w["id"].as_str()?.to_owned(), w)))
        .collect();
    let mut active = Vec::new();
    let mut unresolved = Vec::new();
    let mut seen = BTreeSet::new();
    for wid in requested_ids {
        if !seen.insert(wid.as_str()) {
            continue;
        }
        let Some(wait) = by_id.remove(wid) else {
            return Err(Fault::Rule("NOT_FOUND", json!({"field": "wait_ids", "wait_id": wid})));
        };
        if wait["state"] == "active" {
            active.push(wait);
        } else {
            unresolved.push(json!({
                "kind": "wait_not_active",
                "wait_id": wid,
                "state": wait["state"],
                "reason": "Requested coordination wait is no longer active."
            }));
        }
    }
    Ok((active, unresolved))
}

async fn evaluate_group(
    db: &mut PgConnection,
    (project, sender_session): (&str, Option<&str>),
    (source, input, summary, event_key): (&db::SourceMeta, &format::PrepareInput, &str, &str),
    group: DestinationGroup,
    (planned, unresolved): (&mut Vec<PlannedDestination>, &mut Vec<Value>),
) -> Result<(), Fault> {
    let resolved = resolve_destination_live(db, project, sender_session, &group.target).await?;
    match resolved {
        db::LiveDestination::Unresolved(item) => unresolved.push(item),
        db::LiveDestination::Ready(dest) => {
            let dedup_key = compute_dedup_key(project, event_key, &group.target.destination_key)?;
            let item = format::build_planned_destination(
                (source, input, summary),
                (&group, dest, dedup_key),
            );
            planned.push(item);
        }
    }
    Ok(())
}

// Preserve existing receipts. A replacement handler or new grant needs its own notice.
fn changed_recipient_keys(
    project: &str,
    event_key: &str,
    planned: &mut [PlannedDestination],
    existing: &BTreeMap<String, Value>,
) -> Result<Vec<String>, Fault> {
    let mut keys = Vec::new();
    for dest in planned {
        let Some(old) = existing.get(&dest.dedup_key) else { continue; };
        let Some(recipients) = old["recipients"].as_array() else { continue; };
        let target = &dest.target.destination_key;
        let original = format::snapshot_digest(target, recipients, dest.no_current_handler)?;
        if original != dest.recipient_snapshot_digest {
            let scoped = json!([target, dest.recipient_snapshot_digest]).to_string();
            dest.dedup_key = compute_dedup_key(project, event_key, &scoped)?;
            keys.push(dest.dedup_key.clone());
        }
    }
    Ok(keys)
}

fn compute_event_key(
    project: &str,
    source: &db::SourceMeta,
    event_kind: &str,
    event_id: &str,
) -> Result<String, Fault> {
    let payload = json!(["wait_notice_event:v1", project, source.kind, source.id, event_kind, event_id]);
    Ok(Digest::canonical(&payload)?.to_string())
}

pub(crate) fn compute_dedup_key(
    project: &str,
    event_key: &str,
    destination_key: &str,
) -> Result<String, Fault> {
    let payload = json!(["wait_notice_dispatch:v1", project, event_key, destination_key]);
    Ok(Digest::canonical(&payload)?.to_string())
}

fn build_prepare_response(
    project: &str,
    (plan_id, plan_digest, expires_at): (&str, &str, f64),
    (source, event_kind, event_id, event_key, summary, evidence_refs): (
        &db::SourceMeta,
        &str,
        &str,
        &str,
        &str,
        &[Value],
    ),
    (planned, existing, unresolved): (&[PlannedDestination], &BTreeMap<String, Value>, &[Value]),
) -> Value {
    let mut already_sent = 0usize;
    let mut saved_for_pickup = 0usize;
    let mut history_only = 0usize;
    let items: Vec<Value> = planned
        .iter()
        .map(|p| {
            let prev = existing.get(&p.dedup_key);
            if prev.is_some() { already_sent += 1; }
            if p.expected_delivery_status == "saved_for_pickup" { saved_for_pickup += 1; }
            if p.expected_delivery_status == "history_only" { history_only += 1; }
            format::planned_to_preview_json(p, prev)
        })
        .collect();
    json!({
        "preview_only": true,
        "grants_authority": false,
        "sent": false,
        "turns_started": 0,
        "authorized_route": "wait_notice_send",
        "project_id": project,
        "notice_plan_id": plan_id,
        "plan_digest": plan_digest,
        "expires_at": expires_at,
        "event": {
            "kind": event_kind, "event_id": event_id, "event_key": event_key,
            "source_kind": source.kind, "source_id": source.id, "source_key": source.key,
            "source_title": source.title, "source_revision": source.revision,
            "source_status": source.status_name, "result_summary": summary
        },
        "evidence_refs": evidence_refs,
        "planned_notices": items,
        "unresolved_cases": unresolved,
        "counts": {
            "planned": planned.len(), "already_sent": already_sent,
            "saved_for_pickup": saved_for_pickup, "history_only": history_only,
            "unresolved": unresolved.len()
        }
    })
}
