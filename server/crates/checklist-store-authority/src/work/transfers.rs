mod acceptance;
mod offers;
mod takeover;
use super::{
    Binding, Result, Work, arg_revision,
    attempts::{self, Attempt},
    claims, required_text, reservations, scope_input,
};
use crate::projects::{Fault, id, new_id};
use checklist_domain::{
    authority::{Scopes, VerifiedFiles},
    triages::WorkEvent,
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};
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
    details: Value,
    payload_id: Option<Uuid>,
}

pub(super) async fn offer(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
) -> Result<Offer> {
    let (sql, key) = if method == "work_child_accept" {
        ("SELECT id::text,task_id::text AS task,parent_id::text AS source,details->>'target_session_id' AS target,
         (details->>'target_generation')::bigint AS generation,details->>'target_domain' AS domain,
          state,details::jsonb,payload_id FROM checklist.workflow_records WHERE project_id=$1 AND id=$2 AND family='delegation'", "delegation_id")
    } else {
        ("SELECT id::text,task_id::text AS task,from_attempt_id::text AS source,target_session_id::text AS target,
         target_generation::bigint AS generation,target_domain::text AS domain,state,details::jsonb,
         NULL::uuid AS payload_id FROM checklist.handoffs WHERE project_id=$1 AND id=$2", "offer_id")
    };
    sqlx::query_as(sql)
        .bind(p)
        .bind(id(&args[key])?)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub(super) async fn create_offer(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    method: &str,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Value> {
    let source = attempts::authenticate(db, work, args).await?;
    if source.phase != "implementation" {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    attempts::live_for_transfer(db, work, &source).await?;
    let ancestors = attempts::live_ancestors(db, work, &source).await?;
    let child = method == "work_delegate";
    let target_id = id(&args[if child {
        "child_session_id"
    } else {
        "target_session_id"
    }])?;
    if source.session.as_deref() == Some(target_id) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let target = super::binding(db, work.project, target_id).await?;
    claims::eligible(work, &target, "implementation")?;
    let offer = new_id();
    let mut details = json!({"target_workspace_id":target.workspace,
        "target_workspace_revision":target.workspace_revision,"target_installation":target.installation});
    if child {
        require_child_capacity(db, work, &source, &ancestors).await?;
        let scopes = scope_input(args, proof, Scopes::default())?;
        let bound = attempts::scopes(db, work.project, &source.id, false).await?;
        if !bound.encloses(&scopes) {
            return Err(Fault::code("SCOPE_CONFLICT"));
        }
        details["target_session_id"] = json!(target_id);
        details["target_generation"] = json!(target.generation);
        details["target_domain"] = json!(target.domain);
        offers::delegation(db, work, &source, &scopes, &offer, &mut details).await?;
    } else {
        attempts::require_no_writable_children(db, work.project, &source).await?;
        attempts::require_no_source(db, work.project, &source).await?;
        details["summary"] = json!(required_text(args, "summary", 32000)?);
        sqlx::query(
            "INSERT INTO checklist.handoffs (project_id,id,revision,task_id,from_attempt_id,target_session_id,target_generation,target_domain,state,created_at,details)
             VALUES ($1,$2,1,$3,$4,$5,$6,$7,'offered',statement_timestamp(),$8)",
        ).bind(work.project).bind(&offer).bind(work.task).bind(&source.id).bind(target_id).bind(target.generation)
          .bind(&target.domain).bind(&details).execute(&mut *db).await?;
    }
    work.event(
        method,
        work.ticket["revision"].as_i64().ok_or(Error::Conflict)?,
        json!({"offer_id":offer}),
    );
    details["id"] = json!(offer);
    details["attempt_id"] = json!(source.id);
    details["task_id"] = json!(work.task);
    details["project_id"] = json!(work.project);
    details["target_session_id"] = json!(target.session);
    details["state"] = json!("offered");
    Ok(details)
}

async fn require_child_capacity(
    db: &mut PgConnection,
    work: &Work<'_>,
    source: &Attempt,
    ancestors: &[Attempt],
) -> Result<()> {
    let root = ancestors.last().unwrap_or(source);
    if attempts::descendants(db, work.project, root).await?.len() >= 32 {
        return Err(Fault::code("CAPACITY_EXCEEDED"));
    }
    Ok(())
}

fn inherited_files(
    binding: &Binding,
    source: &Attempt,
    scopes: &mut Scopes,
    proof: Option<&VerifiedFiles>,
) -> Result<()> {
    if let Some(proof) = proof {
        if proof.files().len() != scopes.files.len()
            || proof.files().iter().zip(&scopes.files).any(|(a, b)| {
                a.storage_id != b.storage_id
                    || a.canonical_path != b.canonical_path
                    || a.access != b.access
            })
        {
            return Err(Fault::code("ROOT_MISMATCH"));
        }
        scopes.files = proof.files().to_vec();
    } else if !scopes.files.is_empty()
        && (source.details["workspace_id"] != binding.workspace
            || source.details["workspace_revision"] != binding.workspace_revision)
    {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}

pub(super) async fn accept(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    method: &str,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Value> {
    let offer = offer(db, work.project, method, args).await?;
    let target = work.worker()?;
    acceptance::validate_target(&offer, target)?;
    claims::validate_selection(work, args, "implementation")?;
    let source = attempts::load(db, work.project, &offer.source).await?;
    attempts::live_for_transfer(db, work, &source).await?;
    let ancestors = attempts::live_ancestors(db, work, &source).await?;
    let child = method == "work_child_accept";
    let mut scopes = acceptance::scopes(db, work, &source, &offer, &ancestors, child).await?;
    inherited_files(target, &source, &mut scopes, proof)?;
    let attempt = acceptance::attempt(work, &source, &offer, child);
    let exempt = acceptance::release_source(db, work, &source, &attempt, ancestors, child).await?;
    reservations::validate(db, work, &attempt, &scopes, &exempt).await?;
    let token = attempts::insert(db, work.project, &attempt).await?;
    reservations::replace(db, work, &attempt, &scopes).await?;
    acceptance::publish(db, work, &source, &attempt, &offer, child).await?;
    work.event(
        method,
        work.ticket["revision"].as_i64().ok_or(Error::Conflict)?,
        json!({"attempt_id":attempt.id,"offer_id":offer.id}),
    );
    let mut value = claims::claim_view(work, &attempt, &scopes, token);
    if !child {
        value["handoff_notices"] = notice(
            db,
            work,
            &[source],
            "Handoff accepted. Your earlier implementation claim ended.",
        )
        .await?;
    }
    Ok(value)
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
    let id = work.ticket["active_attempt_id"]
        .as_str()
        .ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
    let old = takeover::previous(db, work, id, args, target).await?;
    let children = attempts::descendants(db, work.project, &old).await?;
    for prior in std::iter::once(&old).chain(&children) {
        attempts::require_no_source(db, work.project, prior).await?;
    }
    let scopes = takeover::scopes(db, work, &old, args, proof, target).await?;
    let next = takeover::attempt(work, &old, reason);
    let details = json!({"taken_over_reason":reason,"taken_over_by_attempt_id":next.id,
        "taken_over_by_session_id":target.session});
    let prior: Vec<Attempt> = children.into_iter().chain([old.clone()]).collect();
    takeover::publish(
        db,
        work,
        &old,
        &next,
        &scopes,
        takeover::Replacement {
            prior: &prior,
            details: &details,
            reason,
        },
    )
    .await
}

async fn set_agent_preference(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    origin: &str,
    reason: &Value,
    reference: &str,
) -> Result<()> {
    let Some(binding) = &work.binding else {
        return Ok(());
    };
    if work.ticket["planned_assignee"]["kind"] == "agent" {
        let details = json!({"planned_assignee":{"kind":"agent","session_id":binding.session,"provider":binding.provider},
            "assignment_reason":reason,"assignment_provenance":{"actor":work.actor.principal,"origin":origin,
               "attempt_id":reference}});
        sqlx::query(
            "UPDATE checklist.tickets SET assigned_session_id=$3,details=details || $4::jsonb ||
             jsonb_build_object('assignment_provenance',($4::jsonb->'assignment_provenance') ||
                 jsonb_build_object('at',statement_timestamp())) WHERE project_id=$1 AND id=$2 AND NOT assigned_owner",
        ).bind(work.project).bind(work.task).bind(&binding.session).bind(details).execute(&mut *db).await?;
        work.ticket = checklist_store_tickets::raw(db, work.project, work.task).await?;
    }
    Ok(())
}

async fn notice(
    db: &mut PgConnection,
    work: &Work<'_>,
    prior: &[Attempt],
    body: &str,
) -> Result<Value> {
    let mut recipients = BTreeMap::<String, (i64, &str, Option<&str>)>::new();
    for old in prior {
        if let (Some(session), Some(generation)) = (&old.session, old.generation)
            && session != &work.actor.issuer
        {
            recipients.insert(session.clone(), (generation, "holder", Some(&old.id)));
        }
    }
    let orchestrator: Option<(String, i64)> = sqlx::query_as(
        "SELECT o.session_id::text,o.authorization_generation::bigint
         FROM checklist.triage_memberships m JOIN checklist.triage_orchestrations o
           ON o.project_id=m.project_id AND o.triage_id=m.triage_id
         WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL AND o.ended_at IS NULL AND o.state='active'",
    ).bind(work.project).bind(work.task).fetch_optional(&mut *db).await?;
    if let Some((session, generation)) =
        orchestrator.filter(|(session, _)| session != &work.actor.issuer)
    {
        recipients
            .entry(session)
            .or_insert((generation, "triage_orchestrator", None));
    }
    let message = new_id();
    let mut eligible = Vec::new();
    for (session, (generation, role, attempt)) in &recipients {
        match super::binding(db, work.project, session).await {
            Ok(binding) if binding.generation == *generation => {
                eligible.push((session, generation, role, attempt))
            }
            Ok(_) | Err(Fault::Rule(..)) => {}
            Err(error) => return Err(error),
        }
    }
    checklist_store_core::lock_record_order(db).await?;
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_session_id,
          author_kind,origin,kind,effective_audience,body,created_at,details)
         VALUES ($1,$2,1,$3,$4,$5,'worker','agent','note','all',$6,statement_timestamp(),'{\"work_role_change\":true}')",
    ).bind(work.project).bind(&message).bind(work.task).bind(&work.actor.principal)
      .bind(&work.actor.issuer).bind(body).execute(&mut *db).await?;
    let mut deliveries = Vec::new();
    for (session, generation, role, attempt) in eligible {
        let id = new_id();
        sqlx::query(
            "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
             recipient_generation,recipient_attempt_id,recipient_role,state,created_at,external_outcome)
             VALUES ($1,$2,1,$3,$4,$5,$6,$7,'queued',statement_timestamp(),'never_dispatched')",
        ).bind(work.project).bind(&id).bind(&message).bind(session).bind(*generation)
          .bind(*attempt).bind(*role).execute(&mut *db).await?;
        deliveries.push(json!({"delivery_id":id,"recipient_session_id":session,"recipient_generation":generation,"state":"queued"}));
    }
    Ok(json!([{"message_id":message,"deliveries":deliveries}]))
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
