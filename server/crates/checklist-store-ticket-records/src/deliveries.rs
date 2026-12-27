//! Read 11: `NoteDeliveries` (`/v1/projects/{p}/messages/{m}/deliveries`).
//! Enforces shared `visible_note.sql` FIRST; uniform 404 before cursor open;
//! never emits `ETag` and never returns `304`; recipient names require `agents_read`.

use crate::{
    RecordReply, RecordScope,
    fence::cursor_from_epoch,
    format::{MAX_DELIVERY_STEPS, clean_timestamp, opt_id, opt_non_empty},
};
use checklist_domain::{
    communication::delivery_timeline::{build_timeline, sanitize_route_receipt},
    protocol::dto::{AnswerRecipient, Delivery, Reason},
};
use checklist_store_activity::CursorKey;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

const NOTE_VISIBLE_EPOCH_SQL: &str = concat!(
    "SELECT i.event_window_epoch,
            extract(epoch FROM transaction_timestamp())::bigint
     FROM checklist.messages m
     LEFT JOIN checklist.conversations c ON (c.project_id, c.id) = (m.project_id, m.conversation_id)
     CROSS JOIN checklist.installation i
     WHERE i.singleton AND m.project_id = $1 AND m.id = $2 AND (",
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    ")"
);

#[derive(sqlx::FromRow)]
struct DeliveryRow {
    id: String,
    message_id: String,
    recipient: Option<String>,
    role: Option<String>,
    state: String,
    created_at: String,
    queued_at: Option<String>,
    acknowledged_at: Option<String>,
    addressed_at: Option<String>,
    waived_at: Option<String>,
    hook_state: Option<String>,
    hook_route: Option<String>,
    hook_written_at: Option<String>,
    hook_reason: Option<String>,
    fenced_at: Option<String>,
    updated_at: Option<String>,
    has_native_closure: bool,
    has_owner_disconnect: bool,
    reaction: Option<String>,
    route_receipts: Value,
    last_route_receipt: Option<Value>,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    key: &CursorKey,
    binding: &Value,
) -> Result<RecordReply, Error> {
    let (epoch, now): (i64, i64) = sqlx::query_as(NOTE_VISIBLE_EPOCH_SQL)
        .bind(scope.project)
        .bind(scope.object)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let page = cursor_from_epoch(scope, key, binding, epoch, now)?;
    let rows: Vec<DeliveryRow> = page
        .fetch_scoped(
            db,
            sqlx::query_as(include_str!("sql/note_deliveries.sql")),
            scope,
            true,
        )
        .await?;
    page.finish(
        scope,
        rows,
        |row| json!(project_delivery(row, scope.can_read_agents)),
        None,
    )
}

fn project_delivery(row: DeliveryRow, can_read_agents: bool) -> Delivery {
    let recipient = can_read_agents
        .then(|| opt_non_empty(row.recipient.as_deref()))
        .flatten();
    let state = normalize_delivery_state(&row.state);
    let steps = build_steps(&row, recipient.as_deref());
    Delivery {
        id: row.id,
        message_id: row.message_id,
        recipient,
        role: opt_id(row.role.as_deref()),
        state,
        created_at: row.created_at,
        queued_at: clean_timestamp(row.queued_at.as_deref()),
        acknowledged_at: clean_timestamp(row.acknowledged_at.as_deref()),
        addressed_at: clean_timestamp(row.addressed_at.as_deref()),
        waived_at: clean_timestamp(row.waived_at.as_deref()),
        steps,
    }
}

fn normalize_delivery_state(raw: &str) -> String {
    if AnswerRecipient::known_state(raw) || matches!(raw, "waived" | "pending") {
        raw.to_owned()
    } else {
        "unknown".to_owned()
    }
}

fn build_steps(row: &DeliveryRow, recipient: Option<&str>) -> Vec<Reason> {
    let receipts = collect_receipts(&row.route_receipts, row.last_route_receipt.as_ref());
    let mut delivery_json = json!({
        "recipient_role": row.role,
        "state": row.state,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
        "acknowledged_at": row.acknowledged_at,
        "addressed_at": row.addressed_at,
        "hook_state": row.hook_state,
        "hook_route": row.hook_route,
        "hook_written_at": row.hook_written_at,
        "hook_reason": row.hook_reason,
        "fenced_at": row.fenced_at,
        "reaction": row.reaction,
    });
    if row.has_native_closure {
        delivery_json["native_closure_ref"] = json!("closed");
    }
    if row.has_owner_disconnect {
        delivery_json["owner_disconnect_ref"] = json!("disconnected");
    }
    let timeline = build_timeline(&delivery_json, &receipts);
    let mut steps: Vec<Reason> = timeline
        .into_iter()
        .take(MAX_DELIVERY_STEPS)
        .filter_map(|event| map_timeline_step(&event, recipient))
        .collect();
    if let Some(waived_at) = clean_timestamp(row.waived_at.as_deref())
        && steps.len() < MAX_DELIVERY_STEPS
    {
        steps.push(Reason {
            text: "Delivery waived".to_owned(),
            actor: None,
            at: Some(waived_at),
        });
    }
    steps
}

fn collect_receipts(list: &Value, legacy: Option<&Value>) -> Vec<Value> {
    let mut out: Vec<Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .take(50)
        .filter_map(sanitize_route_receipt)
        .collect();
    if out.is_empty()
        && let Some(clean) = legacy.and_then(sanitize_route_receipt)
    {
        out.push(clean);
    }
    out
}

fn map_timeline_step(event: &Value, recipient: Option<&str>) -> Option<Reason> {
    let text = opt_non_empty(event["summary"].as_str())?;
    let proves = event["proves_receipt"].as_bool().unwrap_or(false);
    Some(Reason {
        text,
        actor: proves.then(|| recipient.map(str::to_owned)).flatten(),
        at: clean_timestamp(event["occurred_at"].as_str()),
    })
}
