//! Transactional ticket-state checks, ordinary note posting, handler + Triage
//! orchestrator delivery queueing and `external_items` observation updates (`CL-750`).

use checklist_domain::communication::Audience;
use checklist_store_events::EventDraft;
use checklist_store_routing::routing::{self, Target};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::error::ActivityError;
use crate::model::ActivityDeliveryRecord;

const INSERT_MESSAGE_SQL: &str = "INSERT INTO checklist.messages (
     project_id, id, revision, task_id, triage_id, epic_id, reply_to, conversation_id,
     author, author_session_id, author_kind, origin, owner_proof_id, kind,
     audience, effective_audience, body, requires_action, pickup_pending,
     created_at, details, content_source
 ) VALUES (
     $1, $2, 1, $3, NULL, NULL, NULL, NULL,
     $4, NULL, 'system', 'integration_activity', NULL, 'note',
     NULL, 'all', $5, false, $6,
     clock_timestamp(), $7, NULL
 )";

const INSERT_DELIVERY_SQL: &str = "INSERT INTO checklist.deliveries (
     project_id, id, revision, message_id, recipient_session_id, recipient_generation,
     recipient_attempt_id, recipient_role, state, push_state, created_at,
     external_outcome, details
 ) VALUES (
     $1, $2, 1, $3, $4, $5, $6, $7, 'queued', 'unavailable', clock_timestamp(),
     'never_dispatched',
     jsonb_strip_nulls(jsonb_build_object(
         'live_copy', true,
         'recipient_designation_id', $8::uuid,
         'label', $9::text,
         'triage_id', $10::text,
         'recipient_grant', $11::jsonb
     ))
 )
 ON CONFLICT (project_id, message_id, recipient_session_id, recipient_generation)
     WHERE details @> '{\"live_copy\":true}'
 DO NOTHING";

/// Minimal ticket lifecycle status loaded to enforce the open-ticket guard (§6.3).
#[derive(Clone, Debug, Eq, PartialEq, FromRow)]
pub struct TicketActivityState {
    pub archived: bool,
    pub trashed: bool,
    pub purged: bool,
    pub status_category: Option<String>,
}

impl TicketActivityState {
    /// True only when the ticket is open (not Done, Canceled, archived, trashed or purged).
    pub fn is_open(&self) -> bool {
        !self.archived
            && !self.trashed
            && !self.purged
            && !self
                .status_category
                .as_deref()
                .is_some_and(|category| matches!(category, "done" | "canceled" | "cancelled"))
    }
}

/// Parameters for posting one integration activity note inside an open DB transaction.
pub struct PostActivityNoteInput<'a> {
    pub project_id: &'a str,
    pub task_id: &'a str,
    pub provider_id: &'a str,
    pub body: &'a str,
    pub external_item_ids: &'a [String],
    pub external_keys: &'a [String],
    pub snapshot_attachment_ids: &'a [String],
    pub check_run_id: Option<&'a str>,
}

/// Result of inserting one integration activity note and its queued deliveries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostNoteTxOutput {
    pub message_id: String,
    pub author: String,
    pub origin: String,
    pub delivery_status: String,
    pub deliveries: Vec<ActivityDeliveryRecord>,
}

/// Load ticket open/closed state using primary key lookups (`tickets` + `statuses`).
pub async fn load_ticket_activity_state(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
) -> Result<Option<TicketActivityState>, ActivityError> {
    let state = sqlx::query_as::<_, TicketActivityState>(
        "SELECT t.archived, t.trashed, t.purged, s.category AS status_category
         FROM checklist.tickets t
         LEFT JOIN checklist.statuses s
           ON s.project_id = t.project_id AND s.id = t.status_id
         WHERE t.project_id = $1 AND t.id = $2
         FOR SHARE OF t",
    )
    .bind(project_id)
    .bind(task_id)
    .fetch_optional(db)
    .await?;
    Ok(state)
}

/// Post one bounded external activity note authored by `service:integration-<provider>`
/// (`origin = 'integration_activity'`, `requires_action = false`) through Checklist's
/// ordinary handler + Triage orchestrator routing path, granting zero work authority (§6.3).
pub async fn post_activity_note_in_tx(
    db: &mut PgConnection,
    input: &PostActivityNoteInput<'_>,
    events: &mut Vec<EventDraft>,
) -> Result<PostNoteTxOutput, ActivityError> {
    let route = routing::handlers(
        db,
        input.project_id,
        Some(input.task_id),
        None,
        Audience::All,
        None,
    )
    .await?;
    let message_id = route
        .message_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let author = format!("service:integration-{}", input.provider_id);
    insert_activity_message(db, input, &message_id, &author, &route, events).await?;

    let mut deliveries = Vec::with_capacity(route.targets.len());
    for target in route.targets.into_values() {
        deliveries.extend(
            queue_delivery(db, input.project_id, &message_id, &author, target, events).await?,
        );
    }
    let delivery_status = match (deliveries.is_empty(), route.pickup) {
        (false, _) => "queued",
        (true, true) => "saved_for_pickup",
        (true, false) => "history_only",
    };
    Ok(PostNoteTxOutput {
        message_id,
        author,
        origin: "integration_activity".to_owned(),
        delivery_status: delivery_status.to_owned(),
        deliveries,
    })
}

/// Persist a newly refreshed `external-snapshot.json` attachment ID on `external_items`.
pub(crate) async fn update_snapshot_attachment_id(
    db: &mut PgConnection,
    external_item_id: &str,
    attachment_id: &str,
) -> Result<(), ActivityError> {
    sqlx::query(
        "UPDATE checklist.external_items
         SET snapshot_attachment_id = $2,
             updated_at = clock_timestamp()
         WHERE id = $1 AND disposition <> 'tombstone_purged'",
    )
    .bind(external_item_id)
    .bind(attachment_id)
    .execute(db)
    .await?;
    Ok(())
}

async fn insert_activity_message(
    db: &mut PgConnection,
    input: &PostActivityNoteInput<'_>,
    message_id: &str,
    author: &str,
    route: &routing::Route,
    events: &mut Vec<EventDraft>,
) -> Result<(), ActivityError> {
    let details = build_message_details(input, message_id, route);
    checklist_store_core::lock_record_order(db).await?;
    sqlx::query(INSERT_MESSAGE_SQL)
        .bind(input.project_id)
        .bind(message_id)
        .bind(input.task_id)
        .bind(author)
        .bind(input.body)
        .bind(route.pickup)
        .bind(&details)
        .execute(db)
        .await?;
    events.push(message_event(
        input.project_id,
        message_id,
        author,
        "message_saved",
        "message",
        json!({ "task_id": input.task_id, "triage_id": Value::Null }),
    ));
    Ok(())
}

fn build_message_details(
    input: &PostActivityNoteInput<'_>,
    message_id: &str,
    route: &routing::Route,
) -> Value {
    let handlers: Vec<&str> = route.targets.keys().map(String::as_str).collect();
    let mut details = json!({
        "handler_session_ids_at_send": handlers,
        "integration_activity": {
            "provider_id": input.provider_id,
            "external_item_ids": input.external_item_ids,
            "external_keys": input.external_keys,
            "snapshot_attachment_ids": input.snapshot_attachment_ids,
            "check_run_id": input.check_run_id,
        }
    });
    if let Some(mut stale) = route.stale.clone() {
        stale["message_id"] = json!(message_id);
        details["delivery_omissions"] = json!([stale]);
    }
    details
}

async fn queue_delivery(
    db: &mut PgConnection,
    project_id: &str,
    message_id: &str,
    author: &str,
    target: Target,
    events: &mut Vec<EventDraft>,
) -> Result<Option<ActivityDeliveryRecord>, ActivityError> {
    let delivery_id = Uuid::new_v4().to_string();
    checklist_store_core::lock_record_order(db).await?;
    let inserted = sqlx::query(INSERT_DELIVERY_SQL)
        .bind(project_id)
        .bind(&delivery_id)
        .bind(message_id)
        .bind(&target.session)
        .bind(target.generation)
        .bind(&target.attempt)
        .bind(target.role)
        .bind(target.grant.designation.map(|fence| fence.id))
        .bind(&target.label)
        .bind(&target.triage)
        .bind(sqlx::types::Json(target.grant))
        .execute(db)
        .await?
        .rows_affected();
    if inserted == 0 {
        return Ok(None);
    }
    events.push(message_event(
        project_id,
        &delivery_id,
        author,
        "message_delivery_queued",
        "delivery",
        json!({ "message_id": message_id }),
    ));
    Ok(Some(ActivityDeliveryRecord {
        delivery_id,
        recipient_session_id: target.session,
        recipient_generation: target.generation,
        recipient_role: target.role.to_owned(),
        recipient_attempt_id: target.attempt,
    }))
}

fn message_event(
    project_id: &str,
    entity_id: &str,
    actor: &str,
    kind: &str,
    family: &str,
    payload: Value,
) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project_id.to_owned()),
        entity_id: Some(entity_id.to_owned()),
        actor: actor.to_owned(),
        kind: kind.to_owned(),
        entity_kind: Some(family.to_owned()),
        entity_revision: Some(1),
        visibility: "project".to_owned(),
        visibility_key: None,
        owner_proof_id: None,
        payload,
    }
}
