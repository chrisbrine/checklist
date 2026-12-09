mod container;
mod result;
use super::{
    AuthError, DeliveryResult, DesktopProvider, LeaseAction, Recipient, RelayResult, Target,
    lock_codex_thread, require_target, valid_item,
};
use super::{DesktopTransaction, NativePolicy};
use checklist_store_communication_service::communication::{
    NativeRefusalNotice, native_refusal_notice,
};
use checklist_store_core::{Error, mark_external};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_queues::{Job, enqueue_job};
use checklist_store_routing::routing::{ReplyGrant, check_delivery_recipient};
pub use container::container_result;
pub(super) use result::delivery_event;
use result::record_result;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const JOB_KIND: &str = "desktop_delivery";

#[derive(sqlx::FromRow)]
struct Candidate {
    delivery_id: String,
    message_id: String,
    body: String,
    origin: String,
    author: String,
    created_at: String,
    reply_allowed: bool,
    recipient_grant: Value,
}

pub async fn desktop_lease(
    context: DesktopTransaction,
    target: &Target,
    action: LeaseAction,
    policy: &impl NativePolicy,
) -> Result<Value, AuthError> {
    let DesktopTransaction { mut tx, epoch } = context;
    let machine = policy.require_machine_access(&mut tx, epoch).await?;
    let recipient = require_target(&mut tx, &machine, epoch, target, false).await?;
    let machine = machine.issuer_id();
    let result = match action {
        LeaseAction::Claim => claim(&mut tx, target, (machine, None), &recipient, policy).await?,
        LeaseAction::ClaimHint { message_id } if !message_id.is_nil() => {
            claim(
                &mut tx,
                target,
                (machine, Some(message_id)),
                &recipient,
                policy,
            )
            .await?
        }
        LeaseAction::Activate if target.provider == DesktopProvider::Codex => {
            activate(&mut tx, target, machine).await?;
            Value::Null
        }
        LeaseAction::Activate | LeaseAction::ClaimHint { .. } => {
            return Err(Error::InvalidInput.into());
        }
        LeaseAction::Admit { delivery_id, lease } => {
            admit(
                &mut tx,
                target,
                machine,
                (&delivery_id.to_string(), lease),
                &recipient,
                policy,
            )
            .await?
        }
        LeaseAction::Release { delivery_id, lease } => {
            let delivery = delivery_id.to_string();
            let job = live_job(&mut tx, target, machine, &delivery, lease).await?;
            let changed = sqlx::query(
                    "UPDATE checklist.worker_jobs SET state='ready',lease_owner=NULL,lease_until=NULL,
                        available_at=clock_timestamp()+interval '30 seconds'
                     WHERE id=$1 AND NOT EXISTS (SELECT 1 FROM checklist.delivery_effect_attempts WHERE job_id=$1)",
                )
                .bind(job.id)
                .execute(&mut *tx)
                .await?;
            if changed.rows_affected() != 1 {
                return Err(Error::EffectRequiresReconciliation.into());
            }
            json!({"released":true})
        }
    };
    tx.commit().await?;
    Ok(result)
}

pub async fn desktop_result(
    context: DesktopTransaction,
    target: &Target,
    id: Uuid,
    result: &DeliveryResult,
    policy: &impl NativePolicy,
) -> Result<Value, AuthError> {
    let DesktopTransaction { mut tx, epoch } = context;
    let machine = policy.require_machine_access(&mut tx, epoch).await?;
    require_target(&mut tx, &machine, epoch, target, false).await?;
    let delivery = id.to_string();
    let job = job(
        &mut tx,
        target,
        machine.issuer_id(),
        &delivery,
        result.lease,
    )
    .await?;
    let outcome = record_result(&mut tx, target, &delivery, &job, result).await?;
    finish_transaction(tx, outcome.1, false).await?;
    Ok(outcome.0)
}

async fn activate(db: &mut PgConnection, target: &Target, machine: &str) -> Result<(), Error> {
    lock_codex_thread(db, machine, target.conversation).await?;
    sqlx::query(
        "UPDATE checklist.installation SET codex_desktop_activated_at=clock_timestamp()
         WHERE codex_desktop_activated_at IS NULL",
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn claim(
    db: &mut PgConnection,
    target: &Target,
    (machine, expected): (&str, Option<Uuid>),
    recipient: &Recipient,
    policy: &impl NativePolicy,
) -> Result<Value, Error> {
    if target.provider == DesktopProvider::Codex {
        activate(db, target, machine).await?;
    }

    // A current unresolved effect must reconcile before dispatch. Codex
    // serializes on the actual machine/thread across enrollment generations.
    let busy = dispatch_busy(db, target, machine).await?;
    if busy {
        return Ok(Value::Null);
    }

    let Some(candidate) = candidate(db, target, (None, expected)).await? else {
        return Ok(Value::Null);
    };
    require_grant(db, target, &candidate).await?;
    let reply_allowed = reply_invitation(db, target, &candidate, recipient, policy).await?;
    let id = enqueue_job(
        db,
        &Job {
            kind: JOB_KIND,
            dedupe_key: &candidate.delivery_id,
            project_id: Some(&target.project_id),
            machine_id: Some(machine),
            target_id: &candidate.delivery_id,
            target_generation: Some(target.recipient_generation),
        },
    )
    .await?;
    let lease = Uuid::new_v4();
    let expires: String = sqlx::query_scalar(
        "UPDATE checklist.worker_jobs SET state='leased',lease_owner=$2,lease_epoch=lease_epoch+1,
            lease_until=clock_timestamp()+interval '30 seconds'
         WHERE id=$1 AND (state='ready' AND available_at<=clock_timestamp()
               OR state='leased' AND lease_until<=clock_timestamp())
         RETURNING to_char(lease_until,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(id)
    .bind(lease)
    .fetch_optional(db)
    .await?
    .ok_or(Error::LeaseLost)?;
    Ok(json!({
        "delivery_id":candidate.delivery_id, "message_id":candidate.message_id,
        "created_at":candidate.created_at, "author":candidate.author, "origin":candidate.origin,
        "body":candidate.body, "reply_allowed":reply_allowed,
        "lease":lease, "lease_until":expires,
    }))
}

async fn candidate(
    db: &mut PgConnection,
    target: &Target,
    (delivery, message): (Option<&str>, Option<Uuid>),
) -> Result<Option<Candidate>, Error> {
    Ok(sqlx::query_as::<_, Candidate>(
        "SELECT d.id::text AS delivery_id,m.id::text AS message_id,m.body,m.origin,
            m.author::text,to_char(m.created_at,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
            COALESCE(m.details->'reply_allowed'='true'::jsonb
              AND m.details->'reply_used' IS DISTINCT FROM 'true'::jsonb
              AND m.details->>'reply_recipient_session_id'=d.recipient_session_id
              AND m.details->>'reply_recipient_authorization_generation'=d.recipient_generation::text
              AND jsonb_strip_nulls(m.details->'reply_recipient_grant')=d.details->'recipient_grant',false) AS reply_allowed,
            d.details->'recipient_grant' AS recipient_grant
         FROM checklist.deliveries d
         JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         JOIN checklist.projects p ON p.id=d.project_id
         JOIN checklist.project_grants g ON g.project_id=d.project_id AND g.issuer_id=d.recipient_session_id
         CROSS JOIN checklist.installation i
         LEFT JOIN checklist.worker_jobs j ON j.kind='desktop_delivery' AND j.dedupe_key=d.id
         WHERE d.project_id=$1 AND d.recipient_session_id=$2 AND d.recipient_generation=$3
            AND ($4::text IS NULL OR d.id=$4) AND ($6::text IS NULL OR d.message_id=$6)
            AND d.state='queued' AND d.acknowledged_at IS NULL AND d.hook_state IS NULL
            AND d.external_outcome='never_dispatched' AND g.revoked_at IS NULL
            AND d.details->'recipient_grant'->>'project_grant_generation'=g.generation::text
            AND (m.task_id IS NULL OR EXISTS (SELECT 1 FROM checklist.tickets t
                 WHERE t.project_id=m.project_id AND t.id=m.task_id AND NOT t.trashed AND NOT t.purged))
            AND NOT p.archived AND m.kind='note' AND m.reply_to IS NULL AND
              (m.origin='owner_verified'
                OR (m.origin='agent' AND (m.task_id IS NOT NULL OR d.recipient_role='recipient'))
                OR (m.origin='system' AND m.author_kind='system' AND (
                   ($5='claude' AND m.details->>'protected_notice'='work_health')
                   OR m.details#>>'{delivery_notice,reason}'='route_refused')))
            AND ($5 <> 'codex' OR (m.created_at>=i.codex_desktop_activated_at
                 AND m.created_at>=clock_timestamp()-interval '1 hour'
                 AND m.created_at<=clock_timestamp()+interval '60 seconds'))
            AND ($4::text IS NOT NULL OR j.id IS NULL
                 OR j.state='ready' AND j.available_at<=clock_timestamp()
                 OR j.state='leased' AND j.lease_until<=clock_timestamp())
         ORDER BY d.storage_order LIMIT 1",
    )
    .bind(&target.project_id)
    .bind(&target.session_id)
    .bind(target.recipient_generation)
    .bind(delivery)
    .bind(target.provider.name())
    .bind(message.map(|id| id.to_string()))
    .fetch_optional(db)
    .await?)
}

async fn require_grant(
    db: &mut PgConnection,
    target: &Target,
    note: &Candidate,
) -> Result<(), Error> {
    let grant: ReplyGrant =
        serde_json::from_value(note.recipient_grant.clone()).map_err(|_| Error::LeaseLost)?;
    if check_delivery_recipient(
        db,
        &target.project_id,
        &target.session_id,
        target.recipient_generation,
        grant,
    )
    .await?
    {
        Ok(())
    } else {
        Err(Error::LeaseLost)
    }
}

async fn reply_invitation(
    db: &mut PgConnection,
    target: &Target,
    note: &Candidate,
    recipient: &Recipient,
    policy: &impl NativePolicy,
) -> Result<bool, Error> {
    if target.provider != DesktopProvider::Claude || !note.reply_allowed {
        return Ok(false);
    }
    match recipient
        .require_message_send(db, &target.project_id, policy)
        .await
    {
        Ok(()) => Ok(true),
        Err(Error::Unauthorized) => Ok(false),
        Err(error) => Err(error),
    }
}

#[derive(sqlx::FromRow)]
struct JobFence {
    id: Uuid,
    epoch: i64,
    live: bool,
}

async fn job(
    db: &mut PgConnection,
    target: &Target,
    machine: &str,
    delivery: &str,
    lease: Uuid,
) -> Result<JobFence, Error> {
    sqlx::query_as(
        "SELECT j.id,j.lease_epoch AS epoch,
           COALESCE(j.state='leased' AND j.lease_until>clock_timestamp(),false) AS live
         FROM checklist.worker_jobs j
         JOIN checklist.deliveries d ON d.project_id=j.project_id AND d.id=j.target_id
         WHERE j.kind='desktop_delivery' AND j.project_id=$1 AND j.machine_id=$2 AND j.target_id=$3
           AND d.recipient_session_id=$4 AND j.expected_target_generation=$5 AND d.recipient_generation=$5
           AND j.lease_owner=$6 FOR UPDATE OF j",
    )
    .bind(&target.project_id)
    .bind(machine)
    .bind(delivery)
    .bind(&target.session_id)
    .bind(target.recipient_generation)
    .bind(lease)
    .fetch_optional(db)
    .await?
    .ok_or(Error::LeaseLost)
}

async fn live_job(
    db: &mut PgConnection,
    target: &Target,
    machine: &str,
    delivery: &str,
    lease: Uuid,
) -> Result<JobFence, Error> {
    let fence = job(db, target, machine, delivery, lease).await?;
    if fence.live {
        Ok(fence)
    } else {
        Err(Error::LeaseLost)
    }
}

async fn admit(
    db: &mut PgConnection,
    target: &Target,
    machine: &str,
    delivery_lease: (&str, Uuid),
    recipient: &Recipient,
    policy: &impl NativePolicy,
) -> Result<Value, Error> {
    let (delivery, lease) = delivery_lease;
    let job = live_job(db, target, machine, delivery, lease).await?;
    let note = candidate(db, target, (Some(delivery), None))
        .await?
        .ok_or(Error::LeaseLost)?;
    require_grant(db, target, &note).await?;
    let reply_allowed = reply_invitation(db, target, &note, recipient, policy).await?;
    let changed = sqlx::query(
        "UPDATE checklist.deliveries SET external_outcome='unknown'
         WHERE project_id=$1 AND id=$2 AND state='queued' AND acknowledged_at IS NULL AND external_outcome='never_dispatched'",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .execute(&mut *db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::EffectRequiresReconciliation);
    }
    let intent = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.delivery_effect_attempts(project_id,delivery_id,ordinal,intent_id,job_id,lease_epoch,
            recipient_generation,admitted_at,outcome)
         VALUES ($1,$2,0,$3,$4,$5,$6,clock_timestamp(),'unknown')",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .bind(intent)
    .bind(job.id)
    .bind(job.epoch)
    .bind(target.recipient_generation)
    .execute(&mut *db)
    .await?;
    mark_external(db).await?;
    live_job(db, target, machine, delivery, lease).await?;
    Ok(json!({"intent":intent,"reply_allowed":reply_allowed}))
}

async fn dispatch_busy(
    db: &mut PgConnection,
    target: &Target,
    machine: &str,
) -> Result<bool, Error> {
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.worker_jobs j
          JOIN checklist.deliveries d ON d.project_id=j.project_id AND d.id=j.target_id
          JOIN checklist.sessions s ON s.id=d.recipient_session_id
          WHERE j.kind='desktop_delivery' AND
          (d.recipient_session_id=$1 OR ($2 AND j.machine_id=$3 AND s.provider='codex'
           AND s.native_conversation_id=$4)) AND
          (j.state='leased' AND j.lease_until>clock_timestamp()
            OR d.recipient_generation=s.authorization_generation AND s.ended_at IS NULL AND (
              j.state='leased' AND d.external_outcome='unknown'
              OR j.state='ready' AND j.available_at>clock_timestamp())))",
    )
    .bind(&target.session_id)
    .bind(target.provider == DesktopProvider::Codex)
    .bind(machine)
    .bind(target.conversation.to_string())
    .fetch_one(&mut *db)
    .await?;
    Ok(busy)
}
