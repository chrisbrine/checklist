//! Exact scoped notification pointer sealing, validation, and single-message inbox reads (CL-650).

use super::{inbox_page::Scope, *};
pub(super) use checklist_domain::communication::inbox_projection::NotificationRefPayload;
use checklist_domain::communication::inbox_projection::{
    build_inbox_item, exact_envelope, read_route,
};
use checklist_store_core::AuthError;
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub(super) struct PointerRequest<'a> {
    pub(super) delivery_id: Option<&'a str>,
    pub(super) message_id: Option<&'a str>,
    pub(super) notification_ref: Option<&'a str>,
    pub(super) key: &'a [u8],
}

static EXACT_DELIVERY_SQL: OnceLock<String> = OnceLock::new();
static EXACT_MESSAGE_SQL: OnceLock<String> = OnceLock::new();

fn build_exact_sql(filter: &str, suffix: &str) -> String {
    let recipient = INBOX_RECIPIENT.replace("{DIRECT}", "$4");
    let joins = MESSAGE_JOINS.replace("{SUBJECT_JOINS}", SUBJECT_JOINS);
    format!(
        "SELECT d.id::text AS delivery_id, d.message_id::text AS message_id,
                d.project_id::text AS project_id, d.storage_order,
                {DELIVERY_FIELDS} || {ACTIVE_DELIVERY_FIELDS} AS delivery,
                {MESSAGE_FIELDS} || {MESSAGE_SUBJECT} AS message, m.content_source
         FROM checklist.deliveries d
         JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         {joins}
         WHERE d.project_id=$1 AND {filter} AND d.recipient_session_id=$2
           AND d.recipient_generation=$3 AND d.state IN ('queued','acknowledged','addressed')
           AND NOT COALESCE(d.details->'canonical_record_invalid'='true'::jsonb,false)
           AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false)
           AND ({recipient}) {suffix}"
    )
}

#[derive(sqlx::FromRow)]
struct ExactRow {
    delivery_id: String,
    message_id: String,
    project_id: String,
    storage_order: i64,
    delivery: Value,
    message: Value,
    content_source: Option<String>,
}

fn ref_binding(incarnation: Uuid, session_id: &str) -> Result<String, Error> {
    Ok(Digest::canonical(&("notification_ref", incarnation, session_id))?.to_string())
}

pub(super) fn seal_notification_ref(
    incarnation: Uuid,
    session_id: &str,
    now: i64,
    key: &[u8],
    payload: &NotificationRefPayload,
) -> Result<String, Error> {
    let bytes = serde_json::to_vec(payload).map_err(|_| Error::Conflict)?;
    checklist_store_cursors::seal_payload(&bytes, &ref_binding(incarnation, session_id)?, now, key)
}

pub(super) async fn read_exact(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    explicit_project: Option<&str>,
    req: PointerRequest<'_>,
    (native_recovery, carry_deferred, mut budget): (Vec<Value>, bool, InboxBudget),
) -> Result<Box<RawValue>, ReadError> {
    let (incarnation, now): (Uuid, i64) = sqlx::query_as(
        "SELECT incarnation, EXTRACT(EPOCH FROM statement_timestamp())::bigint FROM checklist.installation",
    )
    .fetch_one(&mut *db)
    .await?;
    let (target_project, delivery_id, message_id) =
        resolve_target(scope, explicit_project, &req, (incarnation, now))?;
    let rows = load_exact_rows(db, scope, &target_project, delivery_id.as_deref(), message_id.as_deref()).await?;
    if rows.is_empty() || message_id.as_deref().is_some_and(|m| rows.iter().all(|r| r.message_id != m)) {
        return Err(Error::NotFound.into());
    }
    let first = &rows[0];
    let raw_msg = raw_message(first.message.clone(), first.content_source.as_deref())?;
    let parsed_msg: Value = serde_json::from_str(raw_msg.get()).map_err(|_| Error::Conflict)?;
    let deliveries: Vec<Value> = rows
        .iter()
        .map(|row| decorate_delivery(row, &first.message["subject"], (incarnation, now, scope, req.key)))
        .collect();
    let roles = ReplyRoles::load(db, scope.caller.id.as_str(), scope.caller.generation,
        std::iter::once((first.project_id.as_str(),first.message_id.as_str(),&parsed_msg["expected_response"])),
    ).await?;
    let (item, _) = build_inbox_item(&first.project_id, &first.message_id, parsed_msg, deliveries, scope.caller.id.as_str(), roles.get(&first.project_id, &first.message_id));
    let text = serde_json::to_string(&exact_envelope(item, native_recovery, carry_deferred)).map_err(|_| Error::Conflict)?;
    budget.charge(&text)?;
    RawValue::from_string(text).map_err(|_| Error::Conflict.into())
}

fn resolve_target(
    scope: &Scope<'_>, explicit_project: Option<&str>, req: &PointerRequest<'_>, (incarnation, now): (Uuid, i64),
) -> Result<(String, Option<String>, Option<String>), ReadError> {
    if let Some(token) = req.notification_ref {
        let clear = checklist_store_cursors::open_payload(token, &ref_binding(incarnation, scope.caller.id.as_str())?, now, req.key)?;
        let opened: NotificationRefPayload = serde_json::from_slice(&clear).map_err(|_| ReadError::Auth(AuthError::Store(Error::CursorReset)))?;
        if opened.g != scope.caller.generation {
            return Err(ReadError::Rule("FORBIDDEN", json!({"reason": "notification_ref belongs to a stale session generation."})));
        }
        if explicit_project.is_some_and(|p| p != opened.p)
            || req.delivery_id.is_some_and(|d| d != opened.d)
            || req.message_id.is_some_and(|m| m != opened.m)
        {
            return Err(Error::InvalidInput.into());
        }
        if !scope.projects.iter().any(|p| p == &opened.p) {
            return Err(Error::Unauthorized.into());
        }
        return Ok((opened.p, Some(opened.d), Some(opened.m)));
    }
    let project = explicit_project
        .map(str::to_owned)
        .or_else(|| (scope.projects.len() == 1).then(|| scope.projects[0].clone()))
        .ok_or_else(|| ReadError::Rule("INVALID_INPUT", json!({"field": "project_id"})))?;
    if !scope.projects.iter().any(|p| p == &project) {
        return Err(Error::Unauthorized.into());
    }
    Ok((project, req.delivery_id.map(str::to_owned), req.message_id.map(str::to_owned)))
}

async fn load_exact_rows(
    db: &mut PgConnection, scope: &Scope<'_>, project: &str, delivery_id: Option<&str>, message_id: Option<&str>,
) -> Result<Vec<ExactRow>, ReadError> {
    let direct = scope.eligible.iter().any(|p| p == project);
    let by_del = EXACT_DELIVERY_SQL.get_or_init(|| build_exact_sql("d.id=$7", "")).as_str();
    let by_msg = EXACT_MESSAGE_SQL.get_or_init(|| build_exact_sql("d.message_id=$7", "ORDER BY d.storage_order LIMIT 50")).as_str();
    let target_msg = if let Some(delivery) = delivery_id {
        let initial: Vec<ExactRow> = sqlx::query_as(by_del)
            .bind(project).bind(scope.caller.id.as_str()).bind(scope.caller.generation)
            .bind(direct).bind(scope.designation.map(|d| d.0)).bind(scope.designation.map(|d| d.1))
            .bind(delivery).fetch_all(&mut *db).await?;
        let Some(first) = initial.first() else { return Ok(Vec::new()) };
        first.message_id.clone()
    } else if let Some(msg) = message_id {
        msg.to_owned()
    } else {
        return Err(Error::InvalidInput.into());
    };
    Ok(sqlx::query_as(by_msg)
        .bind(project).bind(scope.caller.id.as_str()).bind(scope.caller.generation)
        .bind(direct).bind(scope.designation.map(|d| d.0)).bind(scope.designation.map(|d| d.1))
        .bind(target_msg).fetch_all(db).await?)
}

fn decorate_delivery(
    row: &ExactRow,
    subject: &Value,
    ctx: (Uuid, i64, &Scope<'_>, &[u8]),
) -> Value {
    let mut del = row.delivery.clone();
    attach_delivery_pointer(
        &mut del,
        subject,
        (&row.project_id, &row.delivery_id, &row.message_id),
        ctx,
    );
    del["storage_order"] = json!(row.storage_order);
    del
}

pub(super) fn attach_delivery_pointer(
    del: &mut Value,
    subject: &Value,
    (project_id, delivery_id, message_id): (&str, &str, &str),
    (incarnation, now, scope, key): (Uuid, i64, &Scope<'_>, &[u8]),
) {
    del["subject"] = subject.clone();
    let payload = NotificationRefPayload {
        p: project_id.to_owned(),
        d: delivery_id.to_owned(),
        m: message_id.to_owned(),
        g: scope.caller.generation,
    };
    let token =
        seal_notification_ref(incarnation, scope.caller.id.as_str(), now, key, &payload).ok();
    if let Some(ref t) = token {
        del["notification_ref"] = json!(t);
    }
    del["read_route"] = read_route(project_id, delivery_id, token.as_deref());
}
