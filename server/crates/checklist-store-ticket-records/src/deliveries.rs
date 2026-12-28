//! Read 11: `NoteDeliveries` (`/v1/projects/{p}/messages/{m}/deliveries`).
//! Enforces shared `visible_note.sql` FIRST; uniform 404 before cursor open;
//! never emits `ETag` and never returns `304`; recipient names require `agents_read`.

use crate::{
    RecordReply, RecordScope,
    fence::cursor_from_epoch,
    format::{
        MAX_DELIVERY_STEPS, normalize_timestamp, normalize_timestamp_value, opt_id, opt_non_empty,
    },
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
    #[sqlx(flatten)]
    times: DeliveryTimes,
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
    transport_receipt: Option<Value>,
}

#[derive(sqlx::FromRow, Default)]
struct DeliveryTimes {
    queued_at: Option<String>,
    acknowledged_at: Option<String>,
    addressed_at: Option<String>,
    waived_at: Option<String>,
}

impl DeliveryTimes {
    // The timeline and the delivery record must show the same normalized times.
    fn normalize(&mut self) {
        for time in [
            &mut self.queued_at,
            &mut self.acknowledged_at,
            &mut self.addressed_at,
            &mut self.waived_at,
        ] {
            *time = normalize_timestamp(time.as_deref());
        }
    }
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

fn project_delivery(mut row: DeliveryRow, can_read_agents: bool) -> Delivery {
    let recipient = can_read_agents
        .then(|| opt_non_empty(row.recipient.as_deref()))
        .flatten();
    row.times.normalize();
    let state = normalize_delivery_state(&row.state);
    let steps = build_steps(&row, recipient.as_deref());
    Delivery {
        id: row.id,
        message_id: row.message_id,
        recipient,
        role: opt_id(row.role.as_deref()),
        state,
        created_at: row.created_at,
        queued_at: row.times.queued_at,
        acknowledged_at: row.times.acknowledged_at,
        addressed_at: row.times.addressed_at,
        waived_at: row.times.waived_at,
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
    let receipts = collect_receipts(&row.route_receipts, row.transport_receipt.as_ref());
    let delivery_json = build_delivery_timeline_input(row);
    let timeline = build_timeline(&delivery_json, &receipts);
    let mut steps: Vec<Reason> = timeline
        .into_iter()
        .take(MAX_DELIVERY_STEPS)
        .filter_map(|event| map_timeline_step(&event, recipient))
        .collect();
    if let Some(waived_at) = &row.times.waived_at
        && steps.len() < MAX_DELIVERY_STEPS
    {
        steps.push(Reason {
            text: "Delivery waived".to_owned(),
            actor: None,
            at: Some(waived_at.clone()),
        });
    }
    steps
}

fn build_delivery_timeline_input(row: &DeliveryRow) -> Value {
    let mut delivery_json = json!({
        "recipient_role": row.role,
        "state": row.state,
        "created_at": row.created_at,
        "acknowledged_at": row.times.acknowledged_at,
        "addressed_at": row.times.addressed_at,
        "hook_state": row.hook_state,
        "hook_route": row.hook_route,
        "hook_written_at": normalize_timestamp(row.hook_written_at.as_deref()),
        "hook_reason": row.hook_reason,
        "reaction": row.reaction,
    });
    if let Some(updated_at) = normalize_timestamp(row.updated_at.as_deref()) {
        delivery_json["updated_at"] = json!(updated_at);
    }
    if let Some(fenced_at) = normalize_timestamp(row.fenced_at.as_deref()) {
        delivery_json["fenced_at"] = json!(fenced_at);
    }
    if row.has_native_closure {
        delivery_json["native_closure_ref"] = json!("closed");
    }
    if row.has_owner_disconnect {
        delivery_json["owner_disconnect_ref"] = json!("disconnected");
    }
    delivery_json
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
        at: normalize_timestamp_value(&event["occurred_at"]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row(state: &str) -> DeliveryRow {
        DeliveryRow {
            id: "del-1".to_owned(),
            message_id: "msg-1".to_owned(),
            recipient: Some("Agent".to_owned()),
            role: Some("implementer".to_owned()),
            state: state.to_owned(),
            created_at: "2026-12-26T16:59:00Z".to_owned(),
            times: DeliveryTimes {
                queued_at: Some("2026-12-26T16:59:00Z".to_owned()),
                ..Default::default()
            },
            hook_state: None,
            hook_route: None,
            hook_written_at: None,
            hook_reason: None,
            fenced_at: None,
            updated_at: Some("2026-12-26T17:04:00Z".to_owned()),
            has_native_closure: false,
            has_owner_disconnect: false,
            reaction: None,
            route_receipts: json!([]),
            transport_receipt: None,
        }
    }

    #[test]
    fn delivery_and_timeline_share_times_and_hide_recipients_without_agents_read() {
        let mut row = sample_row("acknowledged");
        row.times.acknowledged_at = Some("1798304460".to_owned());
        row.times.waived_at = Some("1798304580".to_owned());
        let out = project_delivery(row, false);
        assert_eq!(out.recipient, None);
        assert!(out.steps.iter().all(|step| step.actor.is_none()));
        assert_eq!(out.acknowledged_at.as_deref(), Some("2026-12-26T17:01:00Z"));
        assert!(out.steps.iter().any(|step| step.at == out.acknowledged_at));
        assert_eq!(out.waived_at.as_deref(), Some("2026-12-26T17:03:00Z"));
        assert_eq!(out.steps.last().unwrap().at, out.waived_at);
    }

    #[test]
    fn non_fenced_delivery_emits_zero_fenced_steps_and_formats_epoch_timestamps() {
        let mut row = sample_row("acknowledged");
        row.times.acknowledged_at = Some("2026-12-26T17:00:30Z".to_owned());
        row.times.addressed_at = Some("1798304460".to_owned());
        row.transport_receipt = Some(json!({
            "route": "codex_app_queue",
            "result": "provider_accepted",
            "reason_code": "source_exec",
            "recorded_at": 1_798_304_520,
            "secret": "PRIVATE_MARKER"
        }));
        let out = project_delivery(row, true);
        assert_eq!(out.addressed_at.as_deref(), Some("2026-12-26T17:01:00Z"));
        assert!(
            out.steps
                .iter()
                .all(|s| !s.text.to_ascii_lowercase().contains("fenced"))
        );
        assert!(out.steps.iter().any(|s| {
            s.text.contains("codex_app_queue") && s.at.as_deref() == Some("2026-12-26T17:02:00Z")
        }));
        assert!(!json!(out).to_string().contains("PRIVATE_MARKER"));
    }

    #[test]
    fn fenced_delivery_uses_fenced_at_or_falls_back_to_updated_at() {
        let mut with_ts = sample_row("fenced");
        with_ts.fenced_at = Some("1798304580".to_owned());
        let out = project_delivery(with_ts, true);
        assert!(out.steps.iter().any(|s| {
            s.text.contains("Delivery fenced") && s.at.as_deref() == Some("2026-12-26T17:03:00Z")
        }));

        let without_ts = sample_row("fenced");
        let fallback = project_delivery(without_ts, true);
        assert!(fallback.steps.iter().any(|s| {
            s.text.contains("Delivery fenced") && s.at.as_deref() == Some("2026-12-26T17:04:00Z")
        }));
    }
}
