use super::super::delivery::delivery_event;
use super::super::{
    DesktopProvider, DesktopTransaction, NativePolicy, Target, container_scope,
    require_scoped_target,
};
use checklist_store_communication_service::communication::{
    NativeRefusalNotice, native_refusal_notice,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_events::finish_transaction;
use checklist_store_routing::routing::{ReplyGrant, check_delivery_recipient};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Address {
    project_id: String,
    generation: i64,
    installation: String,
    conversation: String,
    provider: String,
}

pub enum HintFor {
    Message(Uuid),
    Delivery(Uuid),
}

pub async fn hint_target(
    db: &mut PgConnection,
    issuer: &str,
    session: Uuid,
    key: HintFor,
) -> Result<Target, Error> {
    let (message, delivery) = match key {
        HintFor::Message(id) => (Some(id.to_string()), None),
        HintFor::Delivery(id) => (None, Some(id.to_string())),
    };
    let rows: Vec<Address> = sqlx::query_as(
        "SELECT d.project_id::text,s.authorization_generation::bigint AS generation,
                s.native_installation::text AS installation,s.native_conversation_id::text AS conversation,s.provider
         FROM checklist.deliveries d JOIN checklist.sessions s ON s.id=d.recipient_session_id
         WHERE d.recipient_session_id=$1 AND s.machine_id=$2
           AND (d.message_id=$3 OR d.id=$4)
           AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
           AND d.recipient_generation=s.authorization_generation LIMIT 2",
    )
    .bind(session.to_string()).bind(issuer).bind(message).bind(delivery)
    .fetch_all(db).await?;
    let [address] = rows.as_slice() else {
        return Err(Error::Unauthorized);
    };
    Ok(Target {
        project_id: address.project_id.clone(),
        session_id: session.to_string(),
        recipient_generation: address.generation,
        installation: address.installation.clone(),
        conversation: address
            .conversation
            .parse()
            .map_err(|_| Error::Unauthorized)?,
        provider: match address.provider.as_str() {
            "claude" => DesktopProvider::Claude,
            "codex" => DesktopProvider::Codex,
            "gemini" => DesktopProvider::Gemini,
            _ => return Err(Error::Unauthorized),
        },
    })
}

pub async fn inactive_hint(
    context: DesktopTransaction,
    target: &Target,
    message: Uuid,
    policy: &impl NativePolicy,
) -> Result<(), AuthError> {
    let DesktopTransaction { mut tx, epoch } = context;
    let machine = policy.require_machine_access(&mut tx, epoch).await?;
    // A container host's issuer serves the container scope; a Mac host the desktop scope.
    let mut scopes = vec![container_scope(target.provider)];
    if let Some(desktop) = target.provider.desktop_scope() {
        scopes.push(desktop.to_owned());
    }
    let recipient =
        require_scoped_target(&mut tx, (&machine, epoch), target, false, &scopes).await?;
    let delivery = inactive_delivery(&mut tx, target, message, recipient.grant_generation).await?;
    let Some(delivery) = delivery else {
        return Ok(());
    };
    let notice = native_refusal_notice(&mut tx, &target.project_id, &delivery).await?;
    let mut events = notice.events;
    if matches!(notice.outcome, NativeRefusalNotice::Queued) {
        let revision = sqlx::query_scalar::<_, i64>(
            "UPDATE checklist.deliveries SET revision=revision+1,
                  details=jsonb_set(details,'{native_sender_notice}','\"queued\"'::jsonb)
             WHERE project_id=$1 AND id=$2 RETURNING revision",
        )
        .bind(&target.project_id)
        .bind(&delivery)
        .fetch_one(&mut *tx)
        .await
        .map_err(Error::from)?;
        events.push(delivery_event(target, &delivery, revision));
    }
    finish_transaction(tx, events, false).await?;
    Ok(())
}

async fn inactive_delivery(
    db: &mut PgConnection,
    target: &Target,
    message: Uuid,
    grant: i64,
) -> Result<Option<String>, Error> {
    let candidate: Option<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT d.id::text,d.details->'recipient_grant' FROM checklist.deliveries d
         JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         JOIN checklist.projects p ON p.id=d.project_id AND NOT p.archived
         WHERE d.project_id=$1 AND d.recipient_session_id=$2 AND d.recipient_generation=$3
           AND d.message_id=$4 AND d.details->'recipient_grant'->>'project_grant_generation'=$5::text
           AND d.state='queued' AND d.external_outcome='never_dispatched' AND d.acknowledged_at IS NULL
           AND d.hook_state IS NULL AND m.kind='note' AND m.origin='agent' AND m.reply_to IS NULL
           AND (m.task_id IS NOT NULL OR d.recipient_role='recipient')
           AND (m.task_id IS NULL OR EXISTS (SELECT 1 FROM checklist.tickets t
                WHERE t.project_id=d.project_id AND t.id=m.task_id AND NOT t.trashed AND NOT t.purged))
           AND m.created_at BETWEEN statement_timestamp()-interval '1 hour' AND statement_timestamp()+interval '60 seconds'
           AND NOT EXISTS (SELECT 1 FROM checklist.worker_jobs j
                WHERE j.kind='desktop_delivery' AND j.dedupe_key=d.id AND j.state='leased')
         FOR UPDATE OF d",
    )
    .bind(&target.project_id).bind(&target.session_id).bind(target.recipient_generation)
    .bind(message.to_string()).bind(grant.to_string()).fetch_optional(&mut *db).await?;
    let Some((delivery, fence)) = candidate else {
        return Ok(None);
    };
    let fence = serde_json::from_value::<ReplyGrant>(fence).map_err(|_| Error::Unauthorized)?;
    Ok(check_delivery_recipient(
        db,
        &target.project_id,
        &target.session_id,
        target.recipient_generation,
        fence,
    )
    .await?
    .then_some(delivery))
}
