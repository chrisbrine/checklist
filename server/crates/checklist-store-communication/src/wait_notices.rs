//! Authorized coordination dispatch for prepared wait notices (`wait_notice_prepare`, `wait_notice_send`, CL-652).

use crate::{messages, write::Write};
use checklist_store_projects::{Fault, checkpoint::invalid};
use checklist_store_routing::wait_notices::{
    DispatchCounts, NoticeActor, PlannedDestination, VerifiedPlan, build_dispatch_receipt,
    build_send_args, format_send_response, load_verified_plan, parse_body_overrides,
    parse_destination_filter, prepare as prepare_plan, recheck_destinations, record_dispatch,
    select_destinations,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

/// Prepare one scoped notice plan per affected waiting ticket or exact session.
pub async fn prepare(db: &mut PgConnection, work: &Write<'_>, args: &Value) -> Result<Value, Fault> {
    let actor = notice_actor(work);
    prepare_plan(db, work.project, &actor, args).await
}

/// Dispatch prepared scoped notices through the authorized `message_send` coordination route.
pub async fn send(db: &mut PgConnection, work: &mut Write<'_>, args: &Value) -> Result<Value, Fault> {
    let plan_id = args
        .get("notice_plan_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| invalid("notice_plan_id", "valid notice_plan_id from wait_notice_prepare"))?;
    let filter = parse_destination_filter(args)?;
    let overrides = parse_body_overrides(args)?;
    let actor = notice_actor(work);
    let (plan, existing) = load_verified_plan(db, work.project, &actor, plan_id).await?;
    let selected = select_destinations(&plan, filter.as_ref())?;
    let stale = recheck_destinations(db, work.project, work.actor.session.as_deref(), &plan.source_id, &selected, &existing).await?;
    if !stale.is_empty() {
        return Err(Fault::Rule("RECIPIENT_CHANGED", json!({"stale_destinations": stale})));
    }
    let mut receipts = Vec::with_capacity(selected.len());
    let mut counts = DispatchCounts::default();
    for dest in selected {
        let receipt = dispatch_one(db, work, (&plan, dest), (&existing, &overrides), &mut counts).await?;
        receipts.push(receipt);
    }
    Ok(format_send_response(work.project, &plan, receipts, &counts))
}

async fn dispatch_one(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    (plan, dest): (&VerifiedPlan, &PlannedDestination),
    (existing, overrides): (&BTreeMap<String, Value>, &BTreeMap<String, String>),
    counts: &mut DispatchCounts,
) -> Result<Value, Fault> {
    if let Some(prev) = existing.get(&dest.dedup_key) {
        counts.deduplicated += 1;
        let mut replay = prev.clone();
        replay["deduplicated"] = json!(true);
        replay["outcome"] = json!("deduplicated");
        return Ok(replay);
    }
    let body = overrides.get(&dest.target.destination_key).unwrap_or(&dest.body);
    let send_args = build_send_args(plan, dest, body, work.actor.proof.is_some());
    let sent = messages::send(db, work, &send_args).await?;
    let receipt = build_dispatch_receipt(dest, &sent, counts);
    record_dispatch(db, work.project, &work.actor.principal, plan, dest, &receipt).await?;
    Ok(receipt)
}

fn notice_actor<'a>(work: &'a Write<'_>) -> NoticeActor<'a> {
    NoticeActor {
        principal: &work.actor.principal,
        session: work.actor.session.as_deref(),
        generation: work.actor.generation,
        grant: work.actor.grant,
        proof: work.actor.proof,
    }
}
