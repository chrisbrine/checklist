//! Wait-notice plan persistence, deduplication lookups, and recipient rechecks (CL-652).

use super::db::{LiveDestination, PlannedDestination, SourceMeta, resolve_destination_live};
use super::format::NoticeActor;
use super::{WAIT_NOTICE_DISPATCH_FAMILY, WAIT_NOTICE_PLAN_FAMILY};
use checklist_domain::identity::Digest;
use checklist_store_projects::{Fault, checkpoint::invalid};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct VerifiedPlan {
    pub plan_id: String,
    pub incarnation: Uuid,
    pub sender: Value,
    pub source_kind: String,
    pub source_id: String,
    pub source_key: String,
    pub event_kind: String,
    pub event_id: String,
    pub event_key: String,
    pub result_summary: String,
    pub evidence_refs: Vec<Value>,
    pub planned: Vec<PlannedDestination>,
    pub unresolved: Vec<Value>,
}

pub(super) async fn load_existing_dispatches(
    db: &mut PgConnection,
    project: &str,
    dedup_keys: &[String],
) -> Result<BTreeMap<String, Value>, Fault> {
    if dedup_keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT id::text, details FROM checklist.workflow_records
         WHERE project_id=$1 AND family=$2 AND id=ANY($3::text[])",
    )
    .bind(project)
    .bind(WAIT_NOTICE_DISPATCH_FAMILY)
    .bind(dedup_keys)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

pub(super) async fn save_notice_plan(
    db: &mut PgConnection,
    (project, actor): (&str, &NoticeActor<'_>),
    (source, event_kind, event_id, event_key, summary, evidence_refs): (
        &SourceMeta,
        &str,
        &str,
        &str,
        &str,
        &[Value],
    ),
    (planned, unresolved): (&[PlannedDestination], &[Value]),
) -> Result<(String, String, f64), Fault> {
    let inc = current_incarnation(db).await?;
    let sender = sender_identity(db, actor).await?;
    let plan_id = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let stored = VerifiedPlan {
        plan_id: plan_id.clone(),
        incarnation: inc,
        sender,
        source_kind: source.kind.to_owned(),
        source_id: source.id.clone(),
        source_key: source.key.clone(),
        event_kind: event_kind.to_owned(),
        event_id: event_id.to_owned(),
        event_key: event_key.to_owned(),
        result_summary: summary.to_owned(),
        evidence_refs: evidence_refs.to_vec(),
        planned: planned.to_vec(),
        unresolved: unresolved.to_vec(),
    };
    let details = json!(stored);
    let plan_digest = Digest::canonical(&details)?.to_string();
    let task_col = (source.kind == "ticket").then_some(source.id.as_str());
    let expires: f64 = sqlx::query_scalar(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,parent_id,family,revision,state,actor,created_at,details)
         VALUES($1,$2,$3,$4,$5,1,'prepared',$6,clock_timestamp(),$7)
         RETURNING extract(epoch FROM created_at+interval '5 minutes')::double precision",
    )
    .bind(&plan_id)
    .bind(project)
    .bind(task_col)
    .bind(&source.id)
    .bind(WAIT_NOTICE_PLAN_FAMILY)
    .bind(actor.principal)
    .bind(&details)
    .fetch_one(db)
    .await?;
    Ok((plan_id, plan_digest, expires))
}

/// Lock and verify an unexpired `wait_notice_plan` belonging to the calling actor & incarnation.
pub async fn load_verified_plan(
    db: &mut PgConnection,
    project: &str,
    actor: &NoticeActor<'_>,
    plan_id: &str,
) -> Result<(VerifiedPlan, BTreeMap<String, Value>), Fault> {
    let row: Option<Value> = sqlx::query_scalar(
        "SELECT details FROM checklist.workflow_records
         WHERE project_id=$1 AND id=$2 AND family=$3 AND actor=$4
           AND created_at+interval '5 minutes'>clock_timestamp() FOR UPDATE",
    )
    .bind(project)
    .bind(plan_id)
    .bind(WAIT_NOTICE_PLAN_FAMILY)
    .bind(actor.principal)
    .fetch_optional(&mut *db)
    .await?;
    let Some(stored) = row else {
        return Err(Fault::Rule("RECIPIENT_CHANGED", json!({"reason": "notice_plan_missing_or_expired"})));
    };
    let plan: VerifiedPlan =
        serde_json::from_value(stored).map_err(|_| invalid("notice_plan_id", "valid plan"))?;
    let inc = current_incarnation(db).await?;
    let sender = sender_identity(db, actor).await?;
    if plan.incarnation != inc || plan.sender != sender {
        return Err(Fault::Rule("RECIPIENT_CHANGED", json!({"reason": "sender_or_incarnation_changed"})));
    }
    let keys: Vec<String> = plan.planned.iter().map(|p| p.dedup_key.clone()).collect();
    let existing = load_existing_dispatches(db, project, &keys).await?;
    Ok((plan, existing))
}

fn stale_destination(dest: &PlannedDestination, live: LiveDestination) -> Option<Value> {
    match live {
        LiveDestination::Unresolved(u) => Some(json!({
            "destination_key": dest.target.destination_key, "reason": "destination_unresolved", "details": u
        })),
        LiveDestination::Ready(live) if live.snapshot_digest != dest.recipient_snapshot_digest => {
            Some(json!({
                "destination_key": dest.target.destination_key,
                "waiting_task_id": dest.target.waiting_task_id,
                "reason": "recipient_changed_since_prepare",
                "planned_recipients": dest.current_recipients,
                "live_recipients": live.recipients
            }))
        }
        LiveDestination::Ready(live)
            if live.next_allowed_step != dest.next_allowed_step
                || live.expected_delivery_status != dest.expected_delivery_status =>
        {
            Some(
                json!({"destination_key": dest.target.destination_key, "reason":"next_step_changed_since_prepare"}),
            )
        }
        LiveDestination::Ready(_) => None,
    }
}

fn waits_changed(dest: &PlannedDestination, active: &BTreeMap<&str, Value>) -> bool {
    dest.target.wait_ids.iter().any(|id| {
        active
            .get(id.as_str())
            .is_none_or(|state| Some(state) != dest.target.wait_state.get(id))
    })
}

/// Recheck live recipients for all unsent selected destinations; returns any stale entries.
pub async fn recheck_destinations(
    db: &mut PgConnection,
    project: &str,
    sender_session: Option<&str>,
    source: &str,
    selected: &[&PlannedDestination],
    existing: &BTreeMap<String, Value>,
) -> Result<Vec<Value>, Fault> {
    if selected.iter().all(|dest| existing.contains_key(&dest.dedup_key)) {
        return Ok(Vec::new());
    }
    let waits = super::load_waits_for_target(db, project, source, false).await?;
    let active: BTreeMap<_, _> = waits.iter().filter_map(|w| {
        Some((w["id"].as_str()?, super::format::wait_state(w)))
    }).collect();
    let mut stale = Vec::new();
    for dest in selected {
        if existing.contains_key(&dest.dedup_key) {
            continue;
        }
        if waits_changed(dest, &active) {
            stale.push(json!({"destination_key": dest.target.destination_key, "reason":"wait_changed_since_prepare"}));
            continue;
        }
        let live = resolve_destination_live(db, project, sender_session, &dest.target).await?;
        stale.extend(stale_destination(dest, live));
    }
    Ok(stale)
}

/// Record a deduplicated dispatch receipt in `workflow_records` (atomic with message send).
pub async fn record_dispatch(
    db: &mut PgConnection,
    project: &str,
    actor_principal: &str,
    plan: &VerifiedPlan,
    dest: &PlannedDestination,
    receipt: &Value,
) -> Result<(), Fault> {
    let mut stored = receipt.clone();
    stored["event_kind"] = json!(plan.event_kind);
    sqlx::query(
        "INSERT INTO checklist.workflow_records
         (id,project_id,task_id,parent_id,family,revision,state,actor,created_at,details)
         VALUES($1,$2,$3,$4,$5,1,'sent',$6,statement_timestamp(),$7)",
    )
    .bind(&dest.dedup_key)
    .bind(project)
    .bind(&dest.target.waiting_task_id)
    .bind(&plan.source_id)
    .bind(WAIT_NOTICE_DISPATCH_FAMILY)
    .bind(actor_principal)
    .bind(&stored)
    .execute(db)
    .await?;
    Ok(())
}

async fn current_incarnation(db: &mut PgConnection) -> Result<Uuid, Fault> {
    Ok(sqlx::query_scalar("SELECT incarnation FROM checklist.installation")
        .fetch_one(db)
        .await?)
}

/// Resolve verified owner-proof identity tuple `[device_id, device_generation, grant_generation]`.
pub async fn owner_proof_identity(db: &mut PgConnection, proof: Uuid) -> Result<Value, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_array(p.device_id,p.device_generation,g.generation)
         FROM checklist.owner_proofs p JOIN checklist.project_grants g
           ON g.project_id=p.project_id AND g.issuer_id=p.device_id
         WHERE p.challenge_id=$1 AND g.revoked_at IS NULL",
    )
    .bind(proof)
    .fetch_one(db)
    .await?)
}

async fn sender_identity(db: &mut PgConnection, actor: &NoticeActor<'_>) -> Result<Value, Fault> {
    if let Some(proof) = actor.proof {
        return owner_proof_identity(db, proof).await;
    }
    Ok(json!([actor.session, actor.generation, actor.grant]))
}
