use super::*;
use checklist_domain::communication::delivery_timeline::append_route_receipt;

struct ResultFields<'a> {
    push: &'static str,
    outcome: &'static str,
    item: Option<&'a str>,
    notice: Option<NativeRefusalNotice>,
}

fn classify_result<'a>(
    result: &'a RelayResult,
    provider: DesktopProvider,
) -> Result<ResultFields<'a>, Error> {
    let (push, outcome, item) = match (result, provider) {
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
    Ok(ResultFields {
        push,
        outcome,
        item,
        notice: None,
    })
}

type LockedDelivery = (
    Option<Value>,
    Value,
    Option<Value>,
    Option<Value>,
    Option<Value>,
    String,
);

async fn lock_delivery_state(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    job: &JobFence,
    intent: Uuid,
) -> Result<LockedDelivery, Error> {
    sqlx::query_as(
        "SELECT d.details->'desktop_relay_result',d.details->'recipient_grant',
           d.details->'claude_observation_failures',d.details->'transport_receipt',
           d.details->'route_receipts',
           to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.deliveries d JOIN checklist.delivery_effect_attempts a
           ON a.project_id=d.project_id AND a.delivery_id=d.id
         WHERE d.project_id=$1 AND d.id=$2 AND a.job_id=$3 AND a.lease_epoch=$4 AND a.intent_id=$5
           AND a.recipient_generation=d.recipient_generation FOR UPDATE OF d,a",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .bind(job.id)
    .bind(job.epoch)
    .bind(intent)
    .fetch_optional(db)
    .await?
    .ok_or(Error::LeaseLost)
}

pub(super) async fn record_result(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    job: &JobFence,
    input: &DeliveryResult,
) -> Result<(Value, Vec<EventDraft>), Error> {
    let fields = classify_result(&input.result, target.provider)?;
    let (saved, current, failures, prev_receipt, prev_history, now) =
        lock_delivery_state(db, target, delivery, job, input.intent).await?;
    let response = json!({"recorded":true, "push_state":fields.push});
    let observation_failure = match replay_result(target, input, saved.as_ref(), failures.as_ref())?
    {
        Replay::Recorded => return Ok((response, Vec::new())),
        Replay::New(failure) => failure,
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
    let history = HistoryState {
        existing: prev_history,
        legacy: prev_receipt,
        recorded_at: now,
    };
    if let Some((observation, receipt)) = observation_failure {
        let revision =
            save_observation_failure(db, target, delivery, observation, receipt, &history).await?;
        return Ok((response, vec![delivery_event(target, delivery, revision)]));
    }
    let events = finalize_result(db, target, delivery, job, (input, fields, &history)).await?;
    Ok((response, events))
}

struct HistoryState {
    existing: Option<Value>,
    legacy: Option<Value>,
    recorded_at: String,
}

async fn finalize_result(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    job: &JobFence,
    (input, mut fields, history): (&DeliveryResult, ResultFields<'_>, &HistoryState),
) -> Result<Vec<EventDraft>, Error> {
    let mut events = Vec::new();
    if matches!(input.result, RelayResult::Refused) {
        let notice = native_refusal_notice(db, &target.project_id, delivery).await?;
        events = notice.events;
        fields.notice = Some(notice.outcome);
    }
    let revision = save_result(db, target, delivery, job, (input, fields, history)).await?;
    events.push(delivery_event(target, delivery, revision));
    Ok(events)
}

pub(in crate::desktop_observations) fn delivery_event(
    target: &Target,
    id: &str,
    revision: i64,
) -> EventDraft {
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

enum Replay {
    Recorded,
    New(Option<(&'static str, Value)>),
}
fn replay_result(
    target: &Target,
    input: &DeliveryResult,
    saved: Option<&Value>,
    failures: Option<&Value>,
) -> Result<Replay, Error> {
    let encoded = json!(input.result);
    let failure = match &input.result {
        RelayResult::Uncertain {
            receipt: Some(receipt),
        } => {
            let observation = receipt.observation(target)?;
            if saved.and_then(|result| result["kind"].as_str()) != Some("transport_written") {
                return Err(Error::Conflict);
            }
            let receipt = json!(receipt);
            if let Some(previous) = failures.and_then(|values| values.get(observation)) {
                return if previous == &receipt {
                    Ok(Replay::Recorded)
                } else {
                    Err(Error::Conflict)
                };
            }
            Some((observation, receipt))
        }
        _ => {
            if let Some(saved) = saved {
                return if saved == &encoded {
                    Ok(Replay::Recorded)
                } else {
                    Err(Error::Conflict)
                };
            }
            None
        }
    };
    Ok(Replay::New(failure))
}
async fn save_observation_failure(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    observation: &str,
    receipt: Value,
    history: &HistoryState,
) -> Result<i64, Error> {
    let timeline_entry = json!({
        "route": "claude_desktop",
        "result": "uncertain",
        "observation": observation,
        "reason": receipt["reason_code"].as_str().unwrap_or("observation_failed"),
    });
    let (route_receipts, _) = append_route_receipt(
        history.existing.as_ref(),
        history.legacy.as_ref(),
        &timeline_entry,
        &history.recorded_at,
    );
    let revision = sqlx::query_scalar(
        "UPDATE checklist.deliveries SET revision=revision+1,updated_at=clock_timestamp(),
           details=details || jsonb_build_object('transport_receipt',$4::jsonb,
             'route_receipts',$5::jsonb,
             'claude_observation_failures', COALESCE(details->'claude_observation_failures','{}'::jsonb)
                || jsonb_build_object($3::text,$4::jsonb))
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(&target.project_id)
    .bind(delivery)
    .bind(observation)
    .bind(receipt)
    .bind(route_receipts)
    .fetch_one(db)
    .await?;
    Ok(revision)
}
fn build_route_update(
    provider: DesktopProvider,
    push: &str,
    item: Option<&str>,
    history: &HistoryState,
) -> (Value, Value) {
    let result_name = if push == "unavailable" {
        "refused"
    } else {
        push
    };
    let transport = if provider == DesktopProvider::Codex {
        json!({"route":"codex_app_queue","result":result_name,"observer":"codex_state_5_threads_source",
            "source":"vscode","queued_item_id":item,"queue_poll_result":"not_started","open_result":"not_started"})
    } else {
        Value::Null
    };
    let entry = if transport.is_null() {
        json!({"route": "claude_desktop", "result": result_name})
    } else {
        transport.clone()
    };
    let (route_receipts, _) = append_route_receipt(
        history.existing.as_ref(),
        history.legacy.as_ref(),
        &entry,
        &history.recorded_at,
    );
    (transport, route_receipts)
}

async fn save_result(
    db: &mut PgConnection,
    target: &Target,
    delivery: &str,
    job: &JobFence,
    (input, fields, history): (&DeliveryResult, ResultFields<'_>, &HistoryState),
) -> Result<i64, Error> {
    let ResultFields {
        push,
        outcome,
        item,
        notice,
    } = fields;
    let encoded = json!(input.result);
    // Expiry prohibits a new effect. A late, exact receipt still reconciles the
    // already admitted intent and cannot change the recipient state.
    sqlx::query(
        "UPDATE checklist.delivery_effect_attempts SET outcome=$2,provider_effect_id=$3 WHERE intent_id=$1 AND project_id=$4 AND delivery_id=$5 AND job_id=$6 AND lease_epoch=$7",
    )
    .bind(input.intent).bind(outcome).bind(item).bind(&target.project_id)
    .bind(delivery).bind(job.id).bind(job.epoch).execute(&mut *db).await?;
    let (transport, route_receipts) = build_route_update(target.provider, push, item, history);
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.deliveries SET revision=revision+1,external_outcome=$3,push_state=$4,
           provider_effect_id=$5,updated_at=clock_timestamp(),
           details=details || jsonb_build_object('desktop_relay_result',$6::jsonb,
               'desktop_relay_recorded_at',clock_timestamp(),'route_receipts',$9::jsonb)
             || CASE WHEN $7::jsonb='null' THEN '{}'::jsonb ELSE jsonb_build_object('transport_receipt',$7::jsonb) END
             || CASE WHEN $8::jsonb IS NULL OR details->>'native_sender_notice'='queued'
                     THEN '{}'::jsonb ELSE jsonb_build_object('native_sender_notice',$8::jsonb) END
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(&target.project_id).bind(delivery).bind(outcome).bind(push).bind(item)
    .bind(encoded).bind(transport).bind(notice.map(sqlx::types::Json)).bind(route_receipts)
    .fetch_one(&mut *db).await?;
    sqlx::query("UPDATE checklist.worker_jobs SET state='complete' WHERE id=$1")
        .bind(job.id)
        .execute(db)
        .await?;
    Ok(revision)
}
