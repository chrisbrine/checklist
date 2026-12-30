mod closure;
use super::{
    AuthError, DesktopProvider, Followup, Observation, OpenOutcome, ProcessProof, RegistryProof,
    Target, delivery::delivery_event, lock_codex_thread, require_target, valid_item,
};
use super::{DesktopTransaction, NativePolicy};
use checklist_domain::identity::Digest;
use checklist_store_authority::{ClosureBasis, NativeClosure, prepare_closure, reconcile_closure};
use checklist_store_communication::{messages, write::{Actor, Write}};
use checklist_store_core::{Error, mark_external, mark_semantic};
use checklist_store_events::finish_transaction;
use checklist_store_projects::{Fault, ReadError};
use checklist_store_routing::routing::{ReplyGrant, check_delivery_recipient, live_session};
use closure::desktop_closure;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn desktop_observation(
    context: DesktopTransaction,
    target: &Target,
    observation: Observation,
    policy: &impl NativePolicy,
) -> Result<Value, AuthError> {
    if let Observation::Closure { process, registry } = observation {
        return desktop_closure(context, target, process, registry, policy).await;
    }
    let DesktopTransaction { mut tx, epoch } = context;
    let machine = policy.require_machine_access(&mut tx, epoch).await?;
    let recipient = require_target(&mut tx, &machine, epoch, target, false).await?;
    let fields = observation_fields(target.provider, &observation)?;
    let delivery = fields.delivery.to_string();
    let effect = effect(
        &mut tx,
        target,
        machine.issuer_id(),
        &delivery,
        fields.intent,
    )
    .await?;
    require_observation_effect(&mut tx, target, &fields, &effect).await?;
    finish_observation(
        ObservationContext {
            tx,
            machine,
            recipient,
            effect,
            delivery,
        },
        target,
        observation,
        policy,
    )
    .await
    .map_err(AuthError::from)
}
struct ObservationContext {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    machine: super::CallerSnapshot,
    recipient: super::Recipient,
    effect: Effect,
    delivery: String,
}
async fn finish_observation(
    context: ObservationContext,
    target: &Target,
    observation: Observation,
    policy: &impl NativePolicy,
) -> Result<Value, Error> {
    let ObservationContext {
        mut tx,
        machine,
        recipient,
        effect,
        delivery,
    } = context;
    let status = match observation {
        Observation::ClaudeReply { body, .. } => {
            recipient
                .require_message_send(&mut tx, &target.project_id, policy)
                .await?;
            let reply = claude_reply(&mut tx, target, &effect.message_id, &body).await?;
            mark_semantic(&mut tx).await?;
            finish_transaction(tx, reply.1, false).await?;
            return Ok(reply.0);
        }
        Observation::ClaudeStatus { status, .. } => {
            if !effect.claude_status_fresh {
                return Err(Error::LeaseLost);
            }
            status
        }
        Observation::CodexQueue { queue, .. } => {
            let revision = record_queue_observation(&mut tx, target, &delivery, queue).await?;
            let events = revision
                .map(|revision| delivery_event(target, &delivery, revision))
                .into_iter()
                .collect();
            finish_transaction(tx, events, false).await?;
            return Ok(json!({"recorded":true}));
        }
        Observation::CodexReserveOpen { .. } => {
            let machine = machine.issuer_id();
            let admitted =
                effect.may_open && reserve_open(&mut tx, target, machine, &delivery).await?;
            if admitted {
                mark_external(&mut tx).await?;
            }
            tx.commit().await?;
            return Ok(json!({"admitted":admitted}));
        }
        Observation::CodexOpenResult { outcome, .. } => {
            let revision = record_open_result(&mut tx, target, &delivery, outcome).await?;
            let events = revision
                .map(|revision| delivery_event(target, &delivery, revision))
                .into_iter()
                .collect();
            finish_transaction(tx, events, false).await?;
            return Ok(json!({"recorded":true}));
        }
        Observation::Closure { .. } => unreachable!("closure has its own lock order"),
    };
    let events = record_claude_status(&mut tx, target, &delivery, status).await?;
    finish_transaction(tx, events, false).await?;
    Ok(json!({"recorded":true}))
}

struct Fields<'a> {
    delivery: Uuid,
    intent: Uuid,
    item: Option<&'a str>,
    message: Option<Uuid>,
}

fn observation_fields(
    provider: DesktopProvider,
    observation: &Observation,
) -> Result<Fields<'_>, Error> {
    let (delivery, intent, item, message) = match (provider, observation) {
        (
            DesktopProvider::Codex,
            Observation::CodexQueue {
                delivery_id,
                intent,
                item_id,
                ..
            }
            | Observation::CodexReserveOpen {
                delivery_id,
                intent,
                item_id,
            }
            | Observation::CodexOpenResult {
                delivery_id,
                intent,
                item_id,
                ..
            },
        ) if valid_item(item_id) => (*delivery_id, *intent, Some(item_id.as_str()), None),
        (
            DesktopProvider::Claude,
            Observation::ClaudeReply {
                delivery_id,
                intent,
                original_message_id,
                ..
            }
            | Observation::ClaudeStatus {
                delivery_id,
                intent,
                original_message_id,
                ..
            },
        ) => (*delivery_id, *intent, None, Some(*original_message_id)),
        _ => return Err(Error::InvalidInput),
    };
    Ok(Fields {
        delivery,
        intent,
        item,
        message,
    })
}

#[derive(sqlx::FromRow)]
struct Effect {
    provider_effect_id: Option<String>,
    message_id: String,
    recipient_grant: Value,
    may_open: bool,
    claude_status_fresh: bool,
}

async fn effect(
    db: &mut PgConnection,
    target: &Target,
    machine: &str,
    delivery: &str,
    intent: Uuid,
) -> Result<Effect, Error> {
    sqlx::query_as(
        "SELECT d.provider_effect_id,d.message_id::text,d.details->'recipient_grant' AS recipient_grant,
            COALESCE(j.lease_until>clock_timestamp() AND d.state='queued' AND d.acknowledged_at IS NULL
                AND (d.details->>'desktop_relay_recorded_at')::timestamptz <= clock_timestamp()-interval '20 seconds'
                AND d.details->>'queue_observation'='pending',false) AS may_open,
            a.admitted_at>clock_timestamp()-interval '300 seconds' AS claude_status_fresh
         FROM checklist.deliveries d
         JOIN checklist.delivery_effect_attempts a ON a.project_id=d.project_id AND a.delivery_id=d.id
         JOIN checklist.worker_jobs j ON j.id=a.job_id AND j.lease_epoch=a.lease_epoch
         WHERE d.project_id=$1 AND d.id=$2 AND d.recipient_session_id=$3 AND d.recipient_generation=$4
            AND j.machine_id=$5 AND a.intent_id=$6 AND a.recipient_generation=$4
            AND j.kind='desktop_delivery' AND j.state='complete' AND a.outcome='delivered'
            AND d.details->'desktop_relay_result'->>'kind' IN ('provider_accepted','transport_written')",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .bind(&target.session_id)
    .bind(target.recipient_generation)
    .bind(machine)
    .bind(intent)
    .fetch_optional(db)
    .await?
    .ok_or(Error::LeaseLost)
}

async fn record_queue_observation(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    observation: Followup,
) -> Result<Option<i64>, Error> {
    let wire = match observation {
        Followup::Pending => "pending_after_20s",
        Followup::Removed => "removed",
        Followup::RemovedWithExec => "removed_exec_holder",
        Followup::Unreadable => "database_read_error",
    };
    let uncertain = matches!(observation, Followup::RemovedWithExec);
    let revision = sqlx::query_scalar(
        "UPDATE checklist.deliveries SET revision=revision+1,updated_at=clock_timestamp(),
           push_state=CASE WHEN $5 THEN 'uncertain' ELSE push_state END,
           external_outcome=CASE WHEN $5 THEN 'unknown' ELSE external_outcome END,
           details=jsonb_set(details || jsonb_build_object('queue_observation',$3::jsonb),
             '{transport_receipt,queue_poll_result}',to_jsonb($4::text))
         WHERE project_id=$1 AND id=$2 AND details->'queue_observation' IS DISTINCT FROM $3
           AND (details->>'queue_observation' IS NULL OR details->>'queue_observation'='pending')
         RETURNING revision::bigint",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .bind(json!(observation))
    .bind(wire)
    .bind(uncertain)
    .fetch_optional(db)
    .await?;
    Ok(revision)
}

async fn record_open_result(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    outcome: OpenOutcome,
) -> Result<Option<i64>, Error> {
    let prior: (bool, Option<Value>) = sqlx::query_as(
        "SELECT details ? 'desktop_open_reserved',details->'desktop_open_outcome'
         FROM checklist.deliveries WHERE project_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .fetch_one(&mut *db)
    .await?;
    let outcome = json!(outcome);
    match prior {
        (true, Some(value)) if value == outcome => return Ok(None),
        (true, None) => {}
        _ => return Err(Error::LeaseLost),
    }
    let revision = sqlx::query_scalar(
        "UPDATE checklist.deliveries SET revision=revision+1,updated_at=clock_timestamp(),
         details=jsonb_set(details || jsonb_build_object('desktop_open_outcome',$3::jsonb),
            '{transport_receipt,open_result}',$3::jsonb)
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .bind(outcome)
    .fetch_one(db)
    .await?;
    Ok(Some(revision))
}

async fn reserve_open(
    db: &mut PgConnection,
    target: &Target,
    machine: &str,
    delivery: &str,
) -> Result<bool, Error> {
    lock_codex_thread(db, machine, target.conversation).await?;
    let unused: bool = sqlx::query_scalar(
        "SELECT NOT (details ? 'desktop_open_reserved') FROM checklist.deliveries
         WHERE project_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .fetch_one(&mut *db)
    .await?;
    if !unused {
        return Ok(false);
    }
    let reserved = sqlx::query(
        "UPDATE checklist.sessions SET details=details || jsonb_build_object('codex_last_open_at',clock_timestamp())
         WHERE id=$1 AND NOT EXISTS (
           SELECT 1 FROM checklist.sessions prior
           WHERE prior.machine_id=$2 AND prior.provider='codex' AND prior.native_conversation_id=$3
              AND (prior.details->>'codex_last_open_at')::timestamptz > clock_timestamp()-interval '300 seconds'
         )",
    )
    .bind(&target.session_id)
    .bind(machine)
    .bind(target.conversation.to_string())
    .execute(&mut *db)
    .await?
    .rows_affected() == 1;
    if reserved {
        sqlx::query(
            "UPDATE checklist.deliveries SET details=jsonb_set(
              details || '{\"desktop_open_reserved\":true}', '{transport_receipt,open_result}',
              to_jsonb('outcome_unknown'::text)) WHERE project_id=$1 AND id=$2",
        )
        .bind(&target.project_id)
        .bind(delivery)
        .execute(db)
        .await?;
    }
    Ok(reserved)
}

async fn claude_reply(
    db: &mut PgConnection,
    target: &Target,
    message: &str,
    body: &str,
) -> Result<(Value, Vec<checklist_store_events::EventDraft>), Error> {
    let (task, sender): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT task_id::text,details->>'reply_sender_session_id' FROM checklist.messages
         WHERE project_id=$1 AND id=$2 AND details->'reply_allowed'='true'
           AND details->'reply_used' IS DISTINCT FROM 'true'
           AND details->>'reply_recipient_session_id'=$3
           AND details->>'reply_recipient_authorization_generation'=$4::bigint::text",
    )
    .bind(&target.project_id)
    .bind(message)
    .bind(&target.session_id)
    .bind(target.recipient_generation)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Unauthorized)?;
    let mut args = json!({"body":body,"reply_to":message});
    if let Some(task) = task {
        args["task_id"] = json!(task);
    }
    if let Some(sender) = sender.filter(|s| s != "human") {
        args["recipient"] = json!({"kind":"session","session_id":sender});
    }
    // The normal reply command validates the allowance and consumes it once.
    // Its actor is the verified recipient. A reply never runs message_ack.
    send_worker_reply(db, &target.project_id, &target.session_id, &args).await
}

async fn send_worker_reply(
    db: &mut PgConnection, project: &str, session: &str, args: &Value,
) -> Result<(Value, Vec<checklist_store_events::EventDraft>), Error> {
    checklist_store_core::lock_project_work(db, project).await?;
    let archived: bool = sqlx::query_scalar("SELECT archived FROM checklist.projects WHERE id=$1")
        .bind(project).fetch_one(&mut *db).await?;
    if archived { return Err(Error::Unauthorized); }
    let map = |f: Fault| match f { Fault::Rule("INVALID_INPUT", _) => Error::InvalidInput, Fault::Store(e) => e, _ => Error::Unauthorized };
    let live = live_session(db, project, session, None).await.map_err(map)?.ok_or(Error::Unauthorized)?;
    let resolved = checklist_store_projects::keys::resolve_args(db, project, args).await.map_err(map)?;
    let actor = Actor { grant: Some(live.grant()), principal: live.principal, session: Some(live.session_id), generation: Some(live.generation), proof: None, kind: "worker" };
    let mut write = Write { project, actor, events: Vec::new() };
    Ok((messages::send(db, &mut write, &resolved).await.map_err(map)?, write.events))
}

async fn require_observation_effect(
    db: &mut PgConnection,
    target: &Target,
    fields: &Fields<'_>,
    effect: &Effect,
) -> Result<(), Error> {
    let pinned = serde_json::from_value::<ReplyGrant>(effect.recipient_grant.clone())
        .map_err(|_| Error::LeaseLost)?;
    if !check_delivery_recipient(
        db,
        &target.project_id,
        &target.session_id,
        target.recipient_generation,
        pinned,
    )
    .await?
    {
        return Err(Error::LeaseLost);
    }
    if fields
        .item
        .is_some_and(|item| effect.provider_effect_id.as_deref() != Some(item))
        || fields
            .message
            .is_some_and(|mid| effect.message_id != mid.to_string())
    {
        return Err(Error::LeaseLost);
    }
    Ok(())
}
async fn record_claude_status(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    status: super::ClaudeStatus,
) -> Result<Vec<checklist_store_events::EventDraft>, Error> {
    let revision: Option<i64> = sqlx::query_scalar(
            "UPDATE checklist.deliveries SET revision=revision+1,updated_at=statement_timestamp(),
               details=details || jsonb_build_object('host_status',$3::jsonb,'host_status_at',statement_timestamp())
             WHERE project_id=$1 AND id=$2 AND
               (details->'host_status' IS DISTINCT FROM $3 OR details->>'host_status_at' IS NULL)
             RETURNING revision::bigint",
        )
        .bind(&target.project_id)
        .bind(delivery)
        .bind(json!(status))
        .fetch_optional(&mut *db)
        .await?;
    let events = revision
        .map(|revision| delivery_event(target, delivery, revision))
        .into_iter()
        .collect();
    Ok(events)
}
