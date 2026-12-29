mod acceptance;
mod offers;
mod takeover;
#[cfg(test)]
mod tests;
use super::{
    Binding, Result, Work, arg_revision,
    attempts::{self, Attempt},
    claims, required_text, reservations, scope_input,
};
use crate::projects::{Fault, id};
use checklist_domain::{
    authority::{Scopes, VerifiedFiles},
    communication::{TRANSFER_NOTICE_KEY, TransferKind, TransferNotice, TransferRecipient},
    triages::WorkEvent,
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;
#[derive(sqlx::FromRow)]
pub(super) struct Offer {
    id: String,
    pub task: String,
    source: String,
    target: String,
    generation: i64,
    domain: String,
    state: String,
    revision: i64,
    details: Value,
    payload_id: Option<Uuid>,
}
pub(super) async fn offer(db: &mut PgConnection, p: &str, m: &str, a: &Value) -> Result<Offer> {
    let (sql, key) = if m == "work_child_accept" {
        ("SELECT id::text,task_id::text AS task,parent_id::text AS source,details->>'target_session_id' AS target,
         (details->>'target_generation')::bigint AS generation,details->>'target_domain' AS domain,
          state,revision::bigint,details::jsonb,payload_id FROM checklist.workflow_records WHERE project_id=$1 AND id=$2 AND family='delegation'", "delegation_id")
    } else {
        ("SELECT id::text,task_id::text AS task,from_attempt_id::text AS source,target_session_id::text AS target,
         target_generation::bigint AS generation,target_domain::text AS domain,state,revision::bigint,details::jsonb,
         NULL::uuid AS payload_id FROM checklist.handoffs WHERE project_id=$1 AND id=$2", "offer_id")
    };
    let q = sqlx::query_as(sql).bind(p).bind(id(&a[key])?);
    q.fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}
async fn require_child_capacity(
    db: &mut PgConnection,
    w: &Work<'_>,
    src: &Attempt,
    anc: &[Attempt],
) -> Result<()> {
    let root = anc.last().unwrap_or(src);
    if attempts::descendants(db, w.project, root).await?.len() >= 32 {
        return Err(Fault::code("CAPACITY_EXCEEDED"));
    }
    Ok(())
}
fn inherited_files(
    b: &Binding,
    s: &Attempt,
    sc: &mut Scopes,
    pf: Option<&VerifiedFiles>,
) -> Result<()> {
    if let Some(pf) = pf {
        let f = pf.files();
        if f.len() != sc.files.len()
            || f.iter().zip(&sc.files).any(|(a, b)| {
                a.storage_id != b.storage_id
                    || a.canonical_path != b.canonical_path
                    || a.access != b.access
            })
        {
            return Err(Fault::code("ROOT_MISMATCH"));
        }
        sc.files = f.to_vec();
    } else if !sc.files.is_empty()
        && (s.details["workspace_id"] != b.workspace
            || s.details["workspace_revision"] != b.workspace_revision)
    {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}
pub(super) async fn accept(
    db: &mut PgConnection,
    w: &mut Work<'_>,
    m: &str,
    a: &Value,
    pf: Option<&VerifiedFiles>,
) -> Result<Value> {
    let offer = offer(db, w.project, m, a).await?;
    let target = w.worker()?;
    acceptance::validate_target(&offer, target, m, a)?;
    claims::validate_selection(w, a, "implementation")?;
    let source = attempts::load(db, w.project, &offer.source).await?;
    attempts::live_for_transfer(db, w, &source).await?;
    let ancestors = attempts::live_ancestors(db, w, &source).await?;
    let child = m == "work_child_accept";
    let mut scopes = acceptance::scopes(db, w, &source, &offer, &ancestors, child).await?;
    inherited_files(target, &source, &mut scopes, pf)?;
    let attempt = acceptance::attempt(w, &source, &offer, child);
    let exempt = acceptance::release_source(db, w, &source, &attempt, ancestors, child).await?;
    reservations::validate(db, w, &attempt, &scopes, &exempt).await?;
    let token = attempts::insert(db, w.project, &attempt).await?;
    reservations::replace(db, w, &attempt, &scopes).await?;
    acceptance::publish(db, w, &source, &attempt, &offer, child).await?;
    let rev = w.ticket["revision"].as_i64().ok_or(Error::Conflict)?;
    w.event(m, rev, json!({"attempt_id":attempt.id,"offer_id":offer.id}));
    let mut value = claims::claim_view(w, &attempt, &scopes, token);
    if !child {
        value["transfer_kind"] = json!("accepted_transfer");
        let b = "Handoff accepted. Your earlier implementation claim ended.".into();
        let r = holders(w, &[source]);
        value[TRANSFER_NOTICE_KEY] = notice(w, TransferKind::HandoffAccept, r, b)?;
    }
    Ok(value)
}
pub(super) async fn command(
    db: &mut PgConnection,
    w: &mut Work<'_>,
    m: &str,
    a: &Value,
    pf: Option<&VerifiedFiles>,
) -> Result<Value> {
    match m {
        "work_takeover" => takeover(db, w, a, pf).await,
        "work_delegate" | "work_handoff_offer" => offers::create_offer(db, w, m, a, pf).await,
        "work_child_accept" | "work_handoff_accept" => accept(db, w, m, a, pf).await,
        "work_handoff" => offers::withdraw(db, w, a).await,
        _ => Err(Fault::code("UNSUPPORTED_METHOD")),
    }
}
pub(super) async fn takeover(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Value> {
    let target = work.worker()?;
    arg_revision(args, &work.ticket)?;
    let reason = required_text(args, "reason", 4000)?;
    let id = work.ticket["active_attempt_id"].as_str();
    let id = id.ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
    let old = takeover::previous(db, work, id, args, target).await?;
    let children = attempts::descendants(db, work.project, &old).await?;
    for prior in std::iter::once(&old).chain(&children) {
        attempts::require_no_source(db, work.project, prior).await?;
    }
    let scopes = takeover::scopes(db, work, &old, args, proof, target).await?;
    let next = takeover::attempt(work, &old, reason);
    let details = json!({"taken_over_reason":reason,"taken_over_by_attempt_id":next.id,"taken_over_by_session_id":target.session});
    let prior: Vec<Attempt> = children.into_iter().chain([old.clone()]).collect();
    let repl = takeover::Replacement {
        prior: &prior,
        details: &details,
        reason,
    };
    takeover::publish(db, work, &old, &next, &scopes, repl).await
}

async fn set_agent_preference(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    origin: &str,
    reason: &Value,
    reference: &str,
) -> Result<()> {
    if let Some(b) = &work.binding
        && work.ticket["planned_assignee"]["kind"] == "agent"
    {
        let details = json!({"planned_assignee":{"kind":"agent","session_id":b.session,"provider":b.provider},
            "assignment_reason":reason,"assignment_provenance":{"actor":work.actor.principal,"origin":origin,"attempt_id":reference}});
        sqlx::query(
            "UPDATE checklist.tickets SET assigned_session_id=$3,details=details || $4::jsonb ||
             jsonb_build_object('assignment_provenance',($4::jsonb->'assignment_provenance') ||
                 jsonb_build_object('at',statement_timestamp())) WHERE project_id=$1 AND id=$2 AND NOT assigned_owner",
        ).bind(work.project).bind(work.task).bind(&b.session).bind(details).execute(&mut *db).await?;
        work.ticket = checklist_store_tickets::raw(db, work.project, work.task).await?;
    }
    Ok(())
}
fn notice(w: &Work<'_>, k: TransferKind, r: Vec<TransferRecipient>, b: String) -> Result<Value> {
    transfer_notice(w, k, r, (b, None, false))
}
fn transfer_notice(
    w: &Work<'_>,
    kind: TransferKind,
    recipients: Vec<TransferRecipient>,
    (body, observer_body, same_holder_recovery): (String, Option<String>, bool),
) -> Result<Value> {
    let n = TransferNotice {
        kind,
        project_id: w.project.to_owned(),
        task_id: w.task.to_owned(),
        body,
        observer_body,
        same_holder_recovery,
        author: w.actor.principal.clone(),
        author_session_id: w.actor.issuer.clone(),
        author_generation: w.actor.generation,
        recipients,
    };
    Ok(serde_json::to_value(n).map_err(|_| Error::InvalidInput)?)
}
fn holders(w: &Work<'_>, prior: &[Attempt]) -> Vec<TransferRecipient> {
    let me = Some(w.actor.issuer.as_str());
    let map = |a: &Attempt| {
        Some(TransferRecipient {
            session_id: a.session.clone()?,
            generation: a.generation?,
            attempt_id: Some(a.id.clone()),
        })
    };
    prior
        .iter()
        .filter(|a| a.session.as_deref() != me)
        .filter_map(map)
        .collect()
}
async fn encode_delegation(
    db: &mut PgConnection,
    scopes: &Scopes,
) -> Result<(Option<Value>, Option<Uuid>)> {
    const PART_BYTES: usize = 256 * 1024;
    let inline = serde_json::to_value(scopes).map_err(|_| Error::InvalidInput)?;
    let bytes = serde_json::to_vec(&inline).map_err(|_| Error::InvalidInput)?;
    if bytes.len() < PART_BYTES / 2 {
        return Ok((Some(inline), None));
    }
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(Error::InvalidInput.into());
    }
    let payload = Uuid::new_v4();
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    sqlx::query("INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,$3,$4)")
        .bind(payload)
        .bind(bytes.len() as i64)
        .bind(digest.as_ref())
        .bind(bytes.len().div_ceil(PART_BYTES) as i32)
        .execute(&mut *db)
        .await?;
    for (ordinal, part) in bytes.chunks(PART_BYTES).enumerate() {
        sqlx::query(
            "INSERT INTO checklist.payload_parts(payload_id,ordinal,data) VALUES($1,$2,$3)",
        )
        .bind(payload)
        .bind(ordinal as i32)
        .bind(part)
        .execute(&mut *db)
        .await?;
    }
    Ok((None, Some(payload)))
}
