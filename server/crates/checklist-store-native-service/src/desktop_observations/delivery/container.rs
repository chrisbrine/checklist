use super::super::{container_scope, require_scoped_target};
use super::{
    AuthError, DesktopProvider, DesktopTransaction, Error, NativePolicy, PgConnection, ReplyGrant,
    Target, Uuid, Value, check_delivery_recipient, delivery_event, finish_transaction, json,
};
use checklist_domain::communication::{
    container_relay::{Outcome, ROUTE},
    delivery_timeline::append_route_receipt,
};

pub async fn container_result(
    context: DesktopTransaction,
    target: &Target,
    id: Uuid,
    outcome: Outcome,
    policy: &impl NativePolicy,
) -> Result<Value, AuthError> {
    let DesktopTransaction { mut tx, epoch } = context;
    let machine = policy.require_machine_access(&mut tx, epoch).await?;
    require_scoped_target(
        &mut tx,
        (&machine, epoch),
        target,
        false,
        &[container_scope(target.provider)],
    )
    .await?;
    if !matches!(
        target.provider,
        DesktopProvider::Claude | DesktopProvider::Gemini
    ) && matches!(outcome, Outcome::Relayed)
    {
        return Err(Error::InvalidInput.into());
    }
    let id = id.to_string();
    let receipt = outcome.receipt();
    let (previous, history, now) = current_receipt(&mut tx, target, &id).await?;
    if already_recorded(previous.as_ref(), &receipt) {
        return Ok(json!({"recorded":true,"route_receipt":previous}));
    }
    let (route_receipts, appended) =
        append_route_receipt(history.as_ref(), previous.as_ref(), &receipt, &now);
    if !appended {
        return Ok(json!({
            "recorded": true,
            "route_receipt": previous,
            "route_receipts": route_receipts,
        }));
    }
    let revision = sqlx::query_scalar::<_, i64>(
        "UPDATE checklist.deliveries SET revision=revision+1,updated_at=clock_timestamp(),
           details=details || jsonb_build_object('transport_receipt',$3::jsonb,'route_receipts',$4::jsonb)
         WHERE project_id=$1 AND id=$2 RETURNING revision",
    )
    .bind(&target.project_id)
    .bind(&id)
    .bind(&receipt)
    .bind(&route_receipts)
    .fetch_one(&mut *tx)
    .await
    .map_err(Error::from)?;
    finish_transaction(tx, vec![delivery_event(target, &id, revision)], false).await?;
    Ok(json!({"recorded":true,"route_receipt":receipt,"route_receipts":route_receipts}))
}

fn already_recorded(previous: Option<&Value>, receipt: &Value) -> bool {
    previous.is_some_and(|prev| {
        *prev == *receipt || (prev["route"] == ROUTE && prev["result"] == "relayed")
    })
}

async fn current_receipt(
    db: &mut PgConnection,
    target: &Target,
    id: &str,
) -> Result<(Option<Value>, Option<Value>, String), Error> {
    // An inbox acknowledgment can race the host's result. Keep either state intact.
    let (grant, receipt, history, now): (Value, Option<Value>, Option<Value>, String) =
        sqlx::query_as(
            "SELECT d.details->'recipient_grant',d.details->'transport_receipt',
               d.details->'route_receipts',
               to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
             FROM checklist.deliveries d
             JOIN checklist.projects p ON p.id=d.project_id AND NOT p.archived
             JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
             WHERE d.project_id=$1 AND d.id=$2 AND d.recipient_session_id=$3 AND d.recipient_generation=$4
               AND d.state IN ('queued','acknowledged','addressed') AND d.hook_state IS NULL
               AND m.kind='note' AND m.reply_to IS NULL
               AND (m.origin='owner_verified' OR (m.origin='agent'
                   AND (m.task_id IS NOT NULL OR d.recipient_role='recipient')))
               AND (m.task_id IS NULL OR EXISTS (SELECT 1 FROM checklist.tickets t
                    WHERE t.project_id=d.project_id AND t.id=m.task_id AND NOT t.trashed AND NOT t.purged))
             FOR UPDATE OF d",
        )
        .bind(&target.project_id)
        .bind(id)
        .bind(&target.session_id)
        .bind(target.recipient_generation)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Unauthorized)?;
    let grant: ReplyGrant = serde_json::from_value(grant).map_err(|_| Error::Unauthorized)?;
    check_delivery_recipient(
        db,
        &target.project_id,
        &target.session_id,
        target.recipient_generation,
        grant,
    )
    .await?
    .then_some((receipt, history, now))
    .ok_or(Error::Unauthorized)
}
