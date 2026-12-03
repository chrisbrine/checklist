use super::{
    ClaudeStatus, DesktopProvider, Recipient, Target, lock_codex_thread, require_target, valid_item,
};
use crate::{
    Error,
    base::mark_external,
    communication::{ReplyGrant, check_delivery_recipient},
    events::{EventDraft, finish_transaction},
    identity::{AuthError, IdentityService},
    queues::{Job, enqueue_job},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const JOB_KIND: &str = "desktop_delivery";

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum LeaseAction {
    Claim,
    Admit { delivery_id: Uuid, lease: Uuid },
    Release { delivery_id: Uuid, lease: Uuid },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RelayResult {
    ProviderAccepted {
        item_id: Option<String>,
    },
    TransportWritten,
    Refused,
    Uncertain {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<ObservationFailureReceipt>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObservationFailureReceipt {
    HostStatusRecordFailed {
        failed_write: FailedObservationWrite,
        attempts: u8,
        route_generation: String,
        host_status: ClaudeStatus,
    },
    NativeReplyRecordFailed {
        failed_write: FailedObservationWrite,
        attempts: u8,
        route_generation: String,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedObservationWrite {
    DeliveryHostStatus,
    NativeReplyRecord,
}

impl ObservationFailureReceipt {
    fn observation(&self, target: &Target) -> Result<&'static str, Error> {
        if target.provider != DesktopProvider::Claude {
            return Err(Error::InvalidInput);
        }
        let (observation, generation) = match self {
            Self::HostStatusRecordFailed {
                failed_write: FailedObservationWrite::DeliveryHostStatus,
                attempts: 3,
                route_generation,
                ..
            } => ("delivery_host_status", route_generation),
            Self::NativeReplyRecordFailed {
                failed_write: FailedObservationWrite::NativeReplyRecord,
                attempts: 3,
                route_generation,
            } => ("native_reply_record", route_generation),
            _ => return Err(Error::InvalidInput),
        };
        if generation != &target.recipient_generation.to_string() {
            return Err(Error::LeaseLost);
        }
        Ok(observation)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryResult {
    pub lease: Uuid,
    pub intent: Uuid,
    pub result: RelayResult,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Followup {
    Pending,
    Removed,
    RemovedWithExec,
    Unreadable,
}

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

impl IdentityService {
    pub async fn desktop_lease(
        &self,
        bearer: &str,
        target: &Target,
        action: LeaseAction,
    ) -> Result<Value, AuthError> {
        let (mut tx, machine, epoch) = self.desktop_transaction(bearer, target, true).await?;
        let recipient = require_target(&mut tx, &machine, epoch, target, false).await?;
        let machine = machine.issuer_id();
        let result = match action {
            LeaseAction::Claim => claim(&mut tx, target, machine, &recipient).await?,
            LeaseAction::Admit { delivery_id, lease } => {
                admit(
                    &mut tx,
                    target,
                    machine,
                    &delivery_id.to_string(),
                    lease,
                    &recipient,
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
        &self,
        bearer: &str,
        target: &Target,
        id: Uuid,
        result: &DeliveryResult,
    ) -> Result<Value, AuthError> {
        let (mut tx, machine, epoch) = self.desktop_transaction(bearer, target, true).await?;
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
}

async fn claim(
    db: &mut PgConnection,
    target: &Target,
    machine: &str,
    recipient: &Recipient,
) -> Result<Value, Error> {
    if target.provider == DesktopProvider::Codex {
        lock_codex_thread(db, machine, target.conversation).await?;
        sqlx::query(
            "UPDATE checklist.installation SET codex_desktop_activated_at=clock_timestamp()
             WHERE codex_desktop_activated_at IS NULL",
        )
        .execute(&mut *db)
        .await?;
    }

    // A current unresolved effect must reconcile before dispatch. Codex
    // serializes on the actual machine/thread across enrollment generations.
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
    if busy {
        return Ok(Value::Null);
    }

    let Some(candidate) = candidate(db, target, None).await? else {
        return Ok(Value::Null);
    };
    require_grant(db, target, &candidate).await?;
    let reply_allowed = reply_invitation(db, target, &candidate, recipient).await?;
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
    delivery: Option<&str>,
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
            AND ($4::text IS NULL OR d.id=$4)
            AND d.state='queued' AND d.acknowledged_at IS NULL AND d.hook_state IS NULL
            AND d.external_outcome='never_dispatched' AND g.revoked_at IS NULL
            AND d.details->'recipient_grant'->>'project_grant_generation'=g.generation::text
            AND (m.task_id IS NULL OR EXISTS (SELECT 1 FROM checklist.tickets t
                 WHERE t.project_id=m.project_id AND t.id=m.task_id AND NOT t.trashed AND NOT t.purged))
            AND NOT p.archived AND m.kind='note' AND m.reply_to IS NULL AND
              (m.origin='owner_verified' OR (m.origin='agent' AND m.task_id IS NOT NULL)
                OR ($5='claude' AND m.origin='system' AND m.details->>'protected_notice'='work_health'))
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
) -> Result<bool, Error> {
    if target.provider != DesktopProvider::Claude || !note.reply_allowed {
        return Ok(false);
    }
    match recipient.require_message_send(db, &target.project_id).await {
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
    delivery: &str,
    lease: Uuid,
    recipient: &Recipient,
) -> Result<Value, Error> {
    let job = live_job(db, target, machine, delivery, lease).await?;
    let note = candidate(db, target, Some(delivery))
        .await?
        .ok_or(Error::LeaseLost)?;
    require_grant(db, target, &note).await?;
    let reply_allowed = reply_invitation(db, target, &note, recipient).await?;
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

async fn record_result(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    job: &JobFence,
    input: &DeliveryResult,
) -> Result<(Value, Vec<EventDraft>), Error> {
    let (push, outcome, item) = match (&input.result, target.provider) {
        (RelayResult::ProviderAccepted { item_id }, DesktopProvider::Codex)
            if item_id.as_deref().is_none_or(valid_item) =>
        {
            ("provider_accepted", "delivered", item_id.as_deref())
        }
        (RelayResult::TransportWritten, DesktopProvider::Claude) => {
            ("transport_written", "delivered", None)
        }
        (RelayResult::Refused, _) => ("unavailable", "definitively_refused", None),
        (RelayResult::Uncertain { .. }, _) => ("uncertain", "unknown", None),
        _ => return Err(Error::InvalidInput),
    };
    let (saved, current, failures): (Option<Value>, Value, Option<Value>) = sqlx::query_as(
        "SELECT d.details->'desktop_relay_result',d.details->'recipient_grant',
           d.details->'claude_observation_failures'
         FROM checklist.deliveries d JOIN checklist.delivery_effect_attempts a
           ON a.project_id=d.project_id AND a.delivery_id=d.id
         WHERE d.project_id=$1 AND d.id=$2 AND a.job_id=$3 AND a.lease_epoch=$4 AND a.intent_id=$5
           AND a.recipient_generation=d.recipient_generation FOR UPDATE OF d,a",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .bind(job.id)
    .bind(job.epoch)
    .bind(input.intent)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::LeaseLost)?;
    let encoded = json!(input.result);
    let response = json!({"recorded":true, "push_state":push});
    let observation_failure = match &input.result {
        RelayResult::Uncertain {
            receipt: Some(receipt),
        } => {
            let observation = receipt.observation(target)?;
            if saved.as_ref().and_then(|result| result["kind"].as_str())
                != Some("transport_written")
            {
                return Err(Error::Conflict);
            }
            let receipt = json!(receipt);
            if let Some(previous) = failures.as_ref().and_then(|values| values.get(observation)) {
                return if previous == &receipt {
                    Ok((response, Vec::new()))
                } else {
                    Err(Error::Conflict)
                };
            }
            Some((observation, receipt))
        }
        _ => {
            if let Some(saved) = saved {
                return if saved == encoded {
                    Ok((response, Vec::new()))
                } else {
                    Err(Error::Conflict)
                };
            }
            None
        }
    };
    let grant: ReplyGrant = serde_json::from_value(current).map_err(|_| Error::LeaseLost)?;
    if !check_delivery_recipient(
        db,
        &target.project_id,
        &target.session_id,
        target.recipient_generation,
        grant,
    )
    .await?
    {
        return Err(Error::LeaseLost);
    }
    if let Some((observation, receipt)) = observation_failure {
        // Keep one receipt per callback on the original intent. The latest
        // receipt also occupies the legacy transport receipt field.
        let revision = sqlx::query_scalar(
            "UPDATE checklist.deliveries SET revision=revision+1,updated_at=clock_timestamp(),
               details=details || jsonb_build_object('transport_receipt',$4::jsonb,
                 'claude_observation_failures', COALESCE(details->'claude_observation_failures','{}'::jsonb)
                    || jsonb_build_object($3::text,$4::jsonb))
             WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
        )
        .bind(&target.project_id)
        .bind(delivery)
        .bind(observation)
        .bind(receipt)
        .fetch_one(db)
        .await?;
        return Ok((response, vec![delivery_event(target, delivery, revision)]));
    }
    // Expiry prohibits a new effect. A late, exact receipt still reconciles the
    // already admitted intent and cannot change the recipient state.
    sqlx::query(
        "UPDATE checklist.delivery_effect_attempts SET outcome=$2,provider_effect_id=$3 WHERE intent_id=$1 AND project_id=$4 AND delivery_id=$5 AND job_id=$6 AND lease_epoch=$7",
    )
    .bind(input.intent)
    .bind(outcome)
    .bind(item)
    .bind(&target.project_id)
    .bind(delivery)
    .bind(job.id)
    .bind(job.epoch)
    .execute(&mut *db)
    .await?;
    let transport = if target.provider == DesktopProvider::Codex {
        json!({"route":"codex_app_queue","result":if push == "unavailable" {"refused"} else {push},"observer":"codex_state_5_threads_source",
            "source":"vscode","queued_item_id":item,"queue_poll_result":"not_started","open_result":"not_started"})
    } else {
        Value::Null
    };
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.deliveries SET revision=revision+1,external_outcome=$3,push_state=$4,
           provider_effect_id=$5,updated_at=clock_timestamp(),
           details=details || jsonb_build_object('desktop_relay_result',$6::jsonb, 'desktop_relay_recorded_at',clock_timestamp())
             || CASE WHEN $7::jsonb='null' THEN '{}'::jsonb ELSE jsonb_build_object('transport_receipt',$7::jsonb) END
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .bind(outcome)
    .bind(push)
    .bind(item)
    .bind(encoded)
    .bind(transport)
    .fetch_one(&mut *db)
    .await?;
    sqlx::query("UPDATE checklist.worker_jobs SET state='complete' WHERE id=$1")
        .bind(job.id)
        .execute(db)
        .await?;
    Ok((response, vec![delivery_event(target, delivery, revision)]))
}

pub(super) fn delivery_event(target: &Target, id: &str, revision: i64) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(target.project_id.clone()),
        entity_id: Some(id.to_owned()),
        actor: "checklist-native-relay".into(),
        kind: "native_delivery_observed".into(),
        entity_kind: Some("delivery".into()),
        entity_revision: Some(revision),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({}),
    }
}
