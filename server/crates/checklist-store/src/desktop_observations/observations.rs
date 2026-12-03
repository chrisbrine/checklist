use super::{
    DesktopProvider, Followup, Target, delivery::delivery_event, lock_codex_thread, require_target,
    valid_item,
};
use crate::{
    Error,
    admission::{CommandOutcome, ReceiptBody, Terminal},
    authority::{ClosureBasis, NativeClosure, prepare_closure, reconcile_closure},
    base::{mark_external, mark_semantic},
    communication::{self, Author, ReplyGrant, check_delivery_recipient},
    events::finish_transaction,
    identity::{AuthError, IdentityService},
    projects::ReadError,
};
use checklist_domain::identity::Digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Observation {
    ClaudeStatus {
        delivery_id: Uuid,
        intent: Uuid,
        original_message_id: Uuid,
        status: ClaudeStatus,
    },
    ClaudeReply {
        delivery_id: Uuid,
        intent: Uuid,
        original_message_id: Uuid,
        body: String,
    },
    CodexQueue {
        delivery_id: Uuid,
        intent: Uuid,
        item_id: String,
        queue: Followup,
    },
    CodexReserveOpen {
        delivery_id: Uuid,
        intent: Uuid,
        item_id: String,
    },
    CodexOpenResult {
        delivery_id: Uuid,
        intent: Uuid,
        item_id: String,
        outcome: OpenOutcome,
    },
    Closure {
        process: ProcessProof,
        registry: RegistryProof,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenOutcome {
    ExitedZero,
    Failed,
    Refused,
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeStatus {
    Held,
    Refused,
    Expired,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessProof {
    Gone { digest: Digest },
    Replaced { digest: Digest },
    Present,
    Shared,
    Unavailable,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum RegistryProof {
    Absent { digest: Digest },
    Replaced { digest: Digest },
    Present,
    Unavailable,
}

impl IdentityService {
    pub async fn desktop_observation(
        &self,
        bearer: &str,
        target: &Target,
        observation: Observation,
    ) -> Result<Value, AuthError> {
        if let Observation::Closure { process, registry } = observation {
            return self
                .desktop_closure(bearer, target, process, registry)
                .await;
        }
        let (mut tx, machine, epoch) = self.desktop_transaction(bearer, target, true).await?;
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
        let pinned = serde_json::from_value::<ReplyGrant>(effect.recipient_grant)
            .map_err(|_| Error::LeaseLost)?;
        if !check_delivery_recipient(
            &mut tx,
            &target.project_id,
            &target.session_id,
            target.recipient_generation,
            pinned,
        )
        .await?
        {
            return Err(Error::LeaseLost.into());
        }
        if fields
            .item
            .is_some_and(|item| effect.provider_effect_id.as_deref() != Some(item))
            || fields
                .message
                .is_some_and(|mid| effect.message_id != mid.to_string())
        {
            return Err(Error::LeaseLost.into());
        }
        let status = match observation {
            Observation::ClaudeReply { body, .. } => {
                recipient
                    .require_message_send(&mut tx, &target.project_id)
                    .await?;
                let reply = claude_reply(&mut tx, target, &effect.message_id, &body).await?;
                mark_semantic(&mut tx).await?;
                finish_transaction(tx, reply.1, false).await?;
                return Ok(reply.0);
            }
            Observation::ClaudeStatus { status, .. } => {
                if !effect.claude_status_fresh {
                    return Err(Error::LeaseLost.into());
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
        let revision: Option<i64> = sqlx::query_scalar(
            "UPDATE checklist.deliveries SET revision=revision+1,updated_at=statement_timestamp(),
               details=details || jsonb_build_object('host_status',$3::jsonb,'host_status_at',statement_timestamp())
             WHERE project_id=$1 AND id=$2 AND
               (details->'host_status' IS DISTINCT FROM $3 OR details->>'host_status_at' IS NULL)
             RETURNING revision::bigint",
        )
        .bind(&target.project_id)
        .bind(&delivery)
        .bind(json!(status))
        .fetch_optional(&mut *tx)
        .await?;
        let events = revision
            .map(|revision| delivery_event(target, &delivery, revision))
            .into_iter()
            .collect();
        finish_transaction(tx, events, false).await?;
        Ok(json!({"recorded":true}))
    }

    async fn desktop_closure(
        &self,
        bearer: &str,
        target: &Target,
        process: ProcessProof,
        registry: RegistryProof,
    ) -> Result<Value, AuthError> {
        let (mut tx, machine, epoch) = self.desktop_transaction(bearer, target, false).await?;
        let Some((process_state, registry_state, registry_digest)) =
            closure_proof(target.provider, process, registry)
        else {
            require_target(&mut tx, &machine, epoch, target, false).await?;
            tx.commit().await?;
            return Ok(json!({"state":"unknown"}));
        };
        let registry_digest = registry_digest.to_string();
        let proof = NativeClosure {
            project: &target.project_id,
            session: &target.session_id,
            generation: target.recipient_generation,
            installation: &target.installation,
            domain: target.provider.scope(),
            provider: target.provider.name(),
            process_state,
            registry_digest: Some(&registry_digest),
            basis: ClosureBasis::ProcessAndRegistry { registry_state },
        };
        let prepared = prepare_closure(&mut tx, &proof)
            .await
            .map_err(closure_error)?;
        require_target(&mut tx, &machine, epoch, target, true).await?;
        let result = reconcile_closure(&mut tx, &prepared, &proof)
            .await
            .map_err(closure_error)?;
        mark_semantic(&mut tx).await?;
        finish_transaction(tx, result.events, result.wake_jobs).await?;
        Ok(result.outcome)
    }
}

fn closure_proof(
    provider: DesktopProvider,
    process: ProcessProof,
    registry: RegistryProof,
) -> Option<(&'static str, &'static str, Digest)> {
    // Only the dedicated Claude Desktop process has a per-conversation registry.
    if provider != DesktopProvider::Claude {
        return None;
    }
    let (process_state, process_digest) = match process {
        ProcessProof::Gone { digest } => ("gone", digest),
        ProcessProof::Replaced { digest } => ("replaced", digest),
        _ => return None,
    };
    let (registry_state, registry_digest) = match registry {
        RegistryProof::Absent { digest } => ("absent", digest),
        RegistryProof::Replaced { digest } => ("replaced", digest),
        _ => return None,
    };
    (process_digest != registry_digest).then_some((process_state, registry_state, registry_digest))
}

fn closure_error(error: ReadError) -> Error {
    match error {
        ReadError::Auth(error) => error.into(),
        ReadError::Rule(..) => Error::Unauthorized,
    }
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
) -> Result<(Value, Vec<crate::events::EventDraft>), Error> {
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
    let reply = communication::apply(
        db,
        "message_send",
        &target.project_id,
        &args,
        Author::Worker(&target.session_id),
    )
    .await?;
    match reply.outcome {
        CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(value))) => {
            Ok((value, reply.events))
        }
        CommandOutcome::Complete(Terminal::Failure { code, .. }) if code == "INVALID_INPUT" => {
            Err(Error::InvalidInput)
        }
        _ => Err(Error::Unauthorized),
    }
}
