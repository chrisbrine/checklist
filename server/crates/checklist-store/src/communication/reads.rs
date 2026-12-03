use super::{routing, *};
use crate::{
    identity::Subject,
    projects::{ReadError, ResourceView},
};
use checklist_domain::{
    communication::{explicitly_received, preview},
    identity::{Audience, Digest},
};
use serde::Serialize;
use serde_json::value::RawValue;
use futures_util::TryStreamExt;

pub(super) fn closed_status(status: &str) -> bool {
    matches!(status, "done" | "canceled" | "cancelled")
}

const MESSAGE_FIELDS: &str = "(m.details - 'live_copy' - 'reply_sender_grant' - 'reply_recipient_grant') || jsonb_strip_nulls(jsonb_build_object(
   'id',m.id,'project_id',m.project_id,'revision',m.revision,'body',m.body,'kind',m.kind,
   'author',m.author,'author_session_id',COALESCE(m.author_session_id::text,CASE WHEN m.author_kind='owner' THEN 'human' ELSE m.author END),
   'author_display',CASE WHEN m.author_kind='owner' THEN 'You' WHEN m.author_kind='system' THEN 'Checklist'
                       ELSE COALESCE(s.details->>'label','Worker') END,
   'task_id',m.task_id,'triage_id',m.triage_id,'epic_id',m.epic_id,'reply_to',m.reply_to,
   'conversation_id',m.conversation_id,'audience',m.audience,'requires_action',m.requires_action,
   'origin',CASE WHEN m.origin='owner_verified' THEN 'human_ui' ELSE m.origin END,
   'created_at',m.created_at,'pickup_pending',CASE WHEN m.pickup_pending THEN true END,
   'addressed',COALESCE(m.details->'addressed','false'::jsonb))) ||
  jsonb_build_object('subject',jsonb_build_object(
    'kind',CASE WHEN m.task_id IS NOT NULL THEN 'ticket' WHEN m.triage_id IS NOT NULL THEN 'triage'
                WHEN m.epic_id IS NOT NULL THEN 'epic' ELSE 'project' END,
    'id',COALESCE(m.task_id,m.triage_id,m.epic_id,p.id),
    'key',COALESCE(t.key,g.key,e.key),
    'title',CASE WHEN m.task_id IS NOT NULL THEN COALESCE(t.title,'')
                 WHEN m.triage_id IS NOT NULL THEN COALESCE(g.name,'')
                 WHEN m.epic_id IS NOT NULL THEN COALESCE(e.name,'') ELSE p.name END,
    'project_id',p.id,'project_name',p.name))";

const MESSAGE_JOINS: &str = "JOIN checklist.projects p ON p.id=m.project_id
 LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
 LEFT JOIN checklist.triages g ON g.project_id=m.project_id AND g.id=m.triage_id
 LEFT JOIN checklist.epics e ON e.project_id=m.project_id AND e.id=m.epic_id
 LEFT JOIN checklist.sessions s ON s.id=m.author_session_id";

pub(super) async fn message(
    db: &mut PgConnection,
    project: &str,
    message: &str,
) -> Result<Value, Fault> {
    let query = format!(
        "SELECT {MESSAGE_FIELDS} FROM checklist.messages m {MESSAGE_JOINS}
         WHERE m.project_id=$1 AND m.id=$2 AND NOT COALESCE(t.purged,false)"
    );
    sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(project)
        .bind(message)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

// A new adapter field is private until explicitly projected here.
const DELIVERY_FIELDS: &str = "jsonb_strip_nulls(jsonb_build_object(
   'id',d.id,'project_id',d.project_id,'revision',d.revision,'message_id',d.message_id,
   'recipient_session_id',d.recipient_session_id,'recipient_authorization_generation',d.recipient_generation::text,
   'recipient_attempt_id',d.recipient_attempt_id,'recipient_role',d.recipient_role,
   'state',d.state,'push_state',d.push_state,'hook_state',d.hook_state,'created_at',d.created_at,
   'updated_at',d.updated_at,'acknowledged_at',d.acknowledged_at,'external_outcome',d.external_outcome,
   'push_reason',CASE WHEN d.push_state='unavailable'
                     THEN 'Available through authenticated MCP pickup; no native acknowledgment yet.' END,
   'label',d.details->'label','triage_id',d.details->'triage_id','host_status',d.details->'host_status',
   'delivered_at',d.details->'delivered_at','addressed_at',d.details->'addressed_at',
   'host_status_at',d.details->'host_status_at','native_closure_ref',d.details->'native_closure_ref',
   'owner_disconnect_ref',d.details->'owner_disconnect_ref','fenced_at',d.details->'fenced_at',
   'resumed_from_delivery_id',d.details->'resumed_from_delivery_id',
   'relay_skipped_for_delivery_id',d.details->'relay_skipped_for_delivery_id',
   'resumed_native_closure_ref',d.details->'resumed_native_closure_ref',
   'hook_route',d.details->'hook_route','hook_written_at',d.details->'hook_written_at',
   'hook_reason',d.details->'hook_reason'))";

const ACTIVE_DELIVERY_FIELDS: &str = "jsonb_strip_nulls(jsonb_build_object(
   'reaction',d.details->'reaction','reaction_at',d.details->'reaction_at','disposition_id',d.details->'disposition_id'))";

pub(super) fn raw_message(
    mut fields: Value,
    content: Option<&str>,
) -> Result<Box<RawValue>, Error> {
    #[derive(Serialize)]
    struct Message<'a> {
        #[serde(flatten)]
        fields: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<&'a RawValue>,
    }

    let content = content
        .map(serde_json::from_str::<&RawValue>)
        .transpose()
        .map_err(|_| Error::Conflict)?;
    if content.is_some() {
        fields
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("content");
    }
    serde_json::value::to_raw_value(&Message { fields, content }).map_err(|_| Error::Conflict)
}

fn route_receipt(receipt: &Value) -> Option<Value> {
    if receipt["route"] != "codex_app_queue" {
        return None;
    }
    let mut public = json!({"route":"codex_app_queue"});
    for (field, allowed) in [
        ("result", "provider_accepted refused failed uncertain"),
        ("observer", "codex_state_5_threads_source"),
        ("source", "vscode exec mcp subagent unknown"),
        ("reason_code", "source_vscode source_exec source_mcp source_subagent source_unknown thread_missing
            database_missing database_version_unsupported database_locked schema_unrecognized database_read_error
            database_unsafe recipient_invalid route_disabled registration_unproven queue_command_failed queue_outcome_unknown queue_occupied"),
        ("queue_poll_result", "not_started item_unconfirmed removed removed_exec_holder pending_after_20s database_missing
            database_version_unsupported database_locked schema_unrecognized database_read_error database_unsafe
            authorization_changed acknowledged service_restarted queue_occupied"),
        ("open_result", "not_started not_needed loaded_pending state_unknown exec_holder disabled refused
            authorization_changed exited_zero failed outcome_unknown cooldown fence_not_recorded multiple_items"),
    ] {
        if let Some(value) = receipt[field].as_str().filter(|value| allowed.split_whitespace().any(|v| v == *value)) {
            public[field] = json!(value);
        }
    }
    if let Some(item) = receipt["queued_item_id"].as_str().filter(|item| {
        (1..=160).contains(&item.len())
            && item
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }) {
        public["queued_item_id"] = json!(item);
    }
    if let Some(status) = receipt["open_exit_status"]
        .as_i64()
        .filter(|status| (-1..=255).contains(status))
    {
        public["open_exit_status"] = json!(status);
    }
    Some(public)
}

pub(super) async fn delivery(
    db: &mut PgConnection,
    project: &str,
    delivery: &str,
) -> Result<Value, Fault> {
    let query = format!(
        "SELECT {DELIVERY_FIELDS} || {ACTIVE_DELIVERY_FIELDS} FROM checklist.deliveries d WHERE d.project_id=$1 AND d.id=$2"
    );
    sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(project)
        .bind(delivery)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

/// The 3I registry authorizes the exact project and participant, then calls this projection.
pub async fn delivery_list(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    task: Option<&str>,
    triage: Option<&str>,
    caller: &Subject,
) -> Result<Value, ReadError> {
    let (message_task, message_triage, conversation, created_at): (
        Option<String>,
        Option<String>,
        Option<String>,
        Value,
    ) = sqlx::query_as(
        "SELECT m.task_id::text,m.triage_id::text,m.conversation_id::text,to_jsonb(m.created_at)
         FROM checklist.messages m LEFT JOIN checklist.tickets t
           ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE m.project_id=$1 AND m.id=$2 AND NOT COALESCE(t.purged,false)",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    let (subject, selected, scoped) = match (task, triage) {
        (Some(task), None) => ("task_id", task, message_task.as_deref()),
        (None, Some(triage)) if message_task.is_none() => {
            ("triage_id", triage, message_triage.as_deref())
        }
        _ => return Err(Error::InvalidInput.into()),
    };
    if scoped != Some(selected) || !matches!(caller.audience(), Audience::Owner | Audience::Agent) {
        return Err(Error::NotFound.into());
    }
    if let Some(conversation) = conversation.as_deref()
        && caller.audience() != Audience::Owner
        && !exact_participant(
            db,
            project,
            conversation,
            caller.issuer_id(),
            caller.generation,
        )
        .await?
    {
        return Err(Error::NotFound.into());
    }
    let query = format!(
        "SELECT {DELIVERY_FIELDS},d.details->'transport_receipt' FROM checklist.deliveries d
        WHERE d.project_id=$1 AND d.message_id=$2 ORDER BY d.storage_order"
    );
    let rows: Vec<(Value, Option<Value>)> = sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(project)
        .bind(id)
        .fetch_all(db)
        .await?;
    let mut deliveries = Vec::with_capacity(rows.len());
    for (mut row, transport) in rows {
        if let Some(public) = transport.as_ref().and_then(route_receipt) {
            row["route_receipt"] = public;
        }
        let state = match row["state"].as_str() {
            Some("addressed" | "acknowledged") => "acknowledged",
            Some("fenced") => "fenced",
            Some("quarantined") => "quarantined",
            Some("delivered") => "delivered",
            _ => "queued",
        };
        row["state"] = json!(state);
        deliveries.push(row);
    }
    let mut data = json!({"message_id":id,"deliveries":deliveries});
    data[subject] = json!(selected);
    if deliveries.is_empty() {
        data["delivery_status"] = json!("saved_for_pickup");
        data["created_at"] = created_at;
    }
    Ok(data)
}

async fn exact_participant(
    db: &mut PgConnection,
    project: &str,
    conversation: &str,
    session: &str,
    generation: i64,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.conversation_participants
          WHERE project_id=$1 AND conversation_id=$2 AND session_id=$3 AND generation=$4)",
    )
    .bind(project)
    .bind(conversation)
    .bind(session)
    .bind(generation)
    .fetch_one(db)
    .await?)
}

/// The allowed encoded size after deducting the transport envelope. MCP includes
/// a second copy of the result encoded as a JSON string.
#[derive(Clone, Copy)]
pub struct InboxBudget {
    pub bytes: usize,
    pub include_text_copy: bool,
}

const DEFAULT_INBOX_BYTES: usize = 2 * 1024 * 1024;
const MAX_INBOX_ROWS: i64 = 10_000;

fn inbox_too_large() -> ReadError {
    ReadError::Rule("RESULT_TOO_LARGE", json!({}))
}

impl InboxBudget {
    fn charge(&mut self, part: &str) -> Result<(), ReadError> {
        let mut cost = part.len();
        if self.include_text_copy {
            cost += part.len();
            for byte in part.bytes() {
                cost += match byte {
                    b'"' | b'\\' | 8 | 9 | 10 | 12 | 13 => 1,
                    0..=31 => 5,
                    _ => 0,
                };
            }
        }
        self.bytes = self.bytes.checked_sub(cost).ok_or_else(inbox_too_large)?;
        Ok(())
    }
}

pub async fn inbox(
    db: &mut PgConnection,
    caller: &Subject,
    explicit_project: Option<&str>,
    eligible_projects: &[String],
    designated: bool,
    native_recovery: Vec<Value>,
) -> Result<Box<RawValue>, ReadError> {
    bounded_inbox(
        db, caller, explicit_project, eligible_projects, designated, native_recovery,
        InboxBudget { bytes: DEFAULT_INBOX_BYTES, include_text_copy: false },
    )
    .await
}

/// Runs in one snapshot, with one keyset page in flight and a bounded encoded result.
pub async fn bounded_inbox(
    db: &mut PgConnection,
    caller: &Subject,
    explicit_project: Option<&str>,
    eligible_projects: &[String],
    designated: bool,
    native_recovery: Vec<Value>,
    mut budget: InboxBudget,
) -> Result<Box<RawValue>, ReadError> {
    #[derive(Serialize)]
    struct Delivery<'a> {
        #[serde(flatten)]
        fields: Value,
        message: &'a RawValue,
    }

    if caller.audience() != Audience::Agent {
        return Err(Error::Unauthorized.into());
    }
    let session = caller.issuer_id();
    let designation = if designated {
        let current = super::designation::current(
            db,
            session,
            Some(caller.generation),
            Some("session_inbox"),
        )
        .await?
        .ok_or(Error::Unauthorized)?;
        Some((current.0.id, current.1.grant_generation))
    } else {
        None
    };
    let mut projects = if let Some(project) = explicit_project {
        if !eligible_projects.iter().any(|candidate| candidate == project)
            && !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM checklist.deliveries
                 WHERE project_id=$1 AND recipient_session_id=$2 AND recipient_generation=$3
                   AND details->>'recipient_designation_id'=$4::uuid::text)",
            ).bind(project).bind(session).bind(caller.generation).bind(designation.map(|d| d.0))
             .fetch_one(&mut *db).await?
        {
            return Err(Error::Unauthorized.into());
        }
        vec![project.to_owned()]
    } else if designated {
        let projects: Vec<String> = sqlx::query_scalar(
            "SELECT p.id::text FROM checklist.projects p
             WHERE p.id::text=ANY($1) OR EXISTS (
                 SELECT FROM checklist.deliveries d WHERE d.project_id=p.id
                   AND d.recipient_session_id=$2 AND d.recipient_generation=$3
                   AND d.details->>'recipient_designation_id'=$4::uuid::text)
             ORDER BY p.id COLLATE \"C\" LIMIT 2049",
        ).bind(eligible_projects).bind(session).bind(caller.generation).bind(designation.map(|d| d.0))
         .fetch_all(&mut *db).await?;
        if projects.len() > 2048 {
            return Err(inbox_too_large());
        }
        projects
    } else {
        sqlx::query_scalar(
            "SELECT project_id::text FROM checklist.session_projects
             WHERE session_id=$1 AND project_id::text=ANY($2) AND status='active'
               AND generation=$3 ORDER BY inbox_ordinal",
        )
        .bind(session)
        .bind(eligible_projects)
        .bind(caller.generation)
        .fetch_all(&mut *db)
        .await?
    };
    projects.dedup();

    const CHUNK: i64 = 16;
    const PREFIX: &str = r#"{"deliveries":["#;
    const BETWEEN: &str = r#"],"messages":["#;
    const COUNTS: &str = r#"],"skipped_malformed":"#;
    const RECOVERY: &str = r#","native_recovery":"#;
    let recovery = serde_json::to_string(&native_recovery).map_err(|_| Error::Conflict)?;
    for part in [PREFIX, BETWEEN, COUNTS, "0", RECOVERY, &recovery, "}"] {
        budget.charge(part)?;
    }

    let query = format!(
        "SELECT d.storage_order,
            CASE WHEN NOT flags.malformed AND NOT flags.oversized THEN {DELIVERY_FIELDS} || {ACTIVE_DELIVERY_FIELDS} END,
            CASE WHEN NOT flags.malformed AND NOT flags.oversized THEN {MESSAGE_FIELDS} END,
            CASE WHEN NOT flags.malformed AND NOT flags.oversized THEN m.content_source END,
            flags.malformed,flags.oversized
         FROM checklist.deliveries d JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         {MESSAGE_JOINS}
         CROSS JOIN LATERAL (
            SELECT COALESCE(d.details->'canonical_record_invalid'='true'::jsonb,false)
                    OR COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false) AS malformed,
                octet_length(m.body)::bigint + COALESCE(octet_length(m.content_source),0) > $9 AS oversized
         ) AS flags
         WHERE d.project_id=$1 AND d.recipient_session_id=$2 AND d.recipient_generation=$3
           AND d.storage_order>$4 AND d.state IN ('queued','acknowledged','addressed') AND NOT COALESCE(t.purged,false)
           AND (($7 AND NOT (d.details ? 'recipient_designation_id'))
                OR d.details->>'recipient_designation_id'=$5::uuid::text)
           AND (NOT(d.details ? 'recipient_grant')
                OR d.details->'recipient_grant'->>'project_grant_generation'= CASE
                    WHEN d.details ? 'recipient_designation_id' THEN $8::bigint::text
                    ELSE (SELECT g.generation::text FROM checklist.project_grants g
                        WHERE g.project_id=$1 AND g.issuer_id=$2 AND g.revoked_at IS NULL)
                END)
           AND (m.conversation_id IS NULL OR EXISTS (
             SELECT 1 FROM checklist.conversation_participants cp WHERE cp.project_id=m.project_id
               AND cp.conversation_id=m.conversation_id AND cp.session_id=$2 AND cp.generation=$3))
         ORDER BY d.storage_order LIMIT $6");
    let mut deliveries = String::new();
    let mut messages = String::new();
    let mut skipped = 0i64;
    let mut remaining = MAX_INBOX_ROWS;
    for project in projects {
        let direct = eligible_projects.contains(&project);
        // Imported unreadable rows with no determinable recipient are count-only.
        let malformed = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM (SELECT 1 FROM checklist.workflow_records
             WHERE $3 AND project_id=$1 AND family='malformed_delivery' LIMIT $2) AS unreadable",
        )
        .bind(&project)
        .bind(remaining + 1)
        .bind(direct)
        .fetch_one(&mut *db)
        .await?;
        remaining -= malformed;
        if remaining < 0 {
            return Err(inbox_too_large());
        }
        skipped += malformed;
        let mut after = 0;
        loop {
            let limit = CHUNK.min(remaining + 1);
            // Both arrays contain the body. MCP encodes the whole reply twice.
            let copies = if budget.include_text_copy { 4 } else { 2 };
            let body_limit = i64::try_from(budget.bytes / copies).unwrap_or(i64::MAX);
            let mut page = sqlx::query_as::<_, (
                i64, Option<Value>, Option<Value>, Option<String>, bool, bool
            )>(
                sqlx::AssertSqlSafe(query.as_str()),
            )
            .bind(&project)
            .bind(session)
            .bind(caller.generation)
            .bind(after)
            .bind(designation.map(|d| d.0))
            .bind(limit)
            .bind(direct)
            .bind(designation.map(|d| d.1))
            .bind(body_limit)
            .fetch(&mut *db);
            let mut rows = 0;
            while let Some((order, delivery, message, content, malformed, oversized)) = page.try_next().await? {
                after = order;
                rows += 1;
                remaining -= 1;
                if remaining < 0 {
                    return Err(inbox_too_large());
                }
                if malformed {
                    skipped += 1;
                    continue;
                }
                if oversized {
                    return Err(inbox_too_large());
                }
                let mut delivery = delivery.ok_or(Error::Conflict)?;
                let message = message.ok_or(Error::Conflict)?;
                delivery["subject"] = message["subject"].clone();
                let message = raw_message(message, content.as_deref())?;
                let delivery = serde_json::to_string(&Delivery {
                    fields: delivery,
                    message: &message,
                })
                .map_err(|_| Error::Conflict)?;
                budget.charge(message.get())?;
                budget.charge(&delivery)?;
                if !messages.is_empty() {
                    budget.charge(",,")?;
                    messages.push(',');
                    deliveries.push(',');
                }
                messages.push_str(message.get());
                deliveries.push_str(&delivery);
            }
            if rows < limit {
                break;
            }
        }
    }
    let skipped = skipped.to_string();
    budget.charge(&skipped[1..])?;
    RawValue::from_string(format!(
        "{PREFIX}{deliveries}{BETWEEN}{messages}{COUNTS}{skipped}{RECOVERY}{recovery}}}"
    ))
    .map_err(|_| Error::Conflict.into())
}

pub struct ReceivedQuery<'a> {
    pub session: &'a str,
    pub project: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub limit: Option<i64>,
}

pub struct ReceivedPage {
    pub view: ResourceView,
}

const RECEIVED_JOIN: &str = " FROM checklist.deliveries d
   JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
   LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
   LEFT JOIN checklist.statuses st ON st.project_id=t.project_id AND st.id=t.status_id
   LEFT JOIN checklist.sessions sender ON sender.id=m.author_session_id
   WHERE d.recipient_session_id=$1 AND d.project_id::text=ANY($2)
     AND NOT COALESCE(t.purged,false) AND NOT COALESCE(t.trashed,false)";

async fn owner_coverage(
    db: &mut PgConnection,
    owner: &Subject,
    session: &str,
    project: Option<&str>,
) -> Result<Vec<(String, i64)>, ReadError> {
    if owner.audience() != Audience::Owner {
        return Err(Error::Unauthorized.into());
    }
    let issuer: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.issuer_bindings i,checklist.installation v
          WHERE i.id=$1 AND i.kind='owner_device' AND i.generation=$2 AND i.revoked_at IS NULL
            AND v.authority_epoch=$3)",
    )
    .bind(owner.issuer_id())
    .bind(owner.generation)
    .bind(owner.epoch)
    .fetch_one(&mut *db)
    .await?;
    if !issuer {
        return Err(Error::Unauthorized.into());
    }
    let grants: Vec<(String, i64)> = sqlx::query_as(
        "SELECT g.project_id::text,g.generation::bigint FROM checklist.project_grants g
         WHERE g.issuer_id=$1 AND g.revoked_at IS NULL AND ($2::text IS NULL OR g.project_id=$2)
         AND (EXISTS (SELECT 1 FROM checklist.session_projects p
               WHERE p.project_id=g.project_id AND p.session_id=$3)
              OR EXISTS (SELECT 1 FROM checklist.deliveries d
               WHERE d.project_id=g.project_id AND d.recipient_session_id=$3))
         ORDER BY g.project_id COLLATE \"C\"",
    )
    .bind(owner.issuer_id())
    .bind(project)
    .bind(session)
    .fetch_all(db)
    .await?;
    if grants.is_empty() {
        return Err(Error::NotFound.into());
    }
    Ok(grants)
}

/// Page only actual recipient evidence. The transport supplies its private
/// cursor key and performs owner token admission in the same snapshot.
pub async fn received(
    db: &mut PgConnection,
    owner: &Subject,
    query: ReceivedQuery<'_>,
    cursor_key: &[u8],
) -> Result<ReceivedPage, ReadError> {
    let grants = owner_coverage(db, owner, query.session, query.project).await?;
    let projects: Vec<_> = grants.iter().map(|p| p.0.as_str()).collect();
    let (incarnation, now): (Uuid,i64) = sqlx::query_as(
        "SELECT incarnation,EXTRACT(EPOCH FROM statement_timestamp())::bigint FROM checklist.installation",
    ).fetch_one(&mut *db).await?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(Error::InvalidInput.into());
    }
    let event: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq),0) FROM checklist.events
         WHERE project_id::text=ANY($1) AND (entity_kind IN ('message','delivery','session','task','status','attempt')
                 OR kind='message_delivery_updated')",
    ).bind(&projects).fetch_one(&mut *db).await?;
    let send_target = if let Some(project) = query.project {
        routing::recipient(db, project, query.session)
            .await?
            .map(|s| json!({"recipient_generation":s.generation.to_string()}))
    } else {
        None
    };
    let binding = json!([
        incarnation,
        owner.epoch,
        owner.issuer_id(),
        owner.generation,
        grants,
        query.session,
        query.project,
        limit,
        event,
        send_target
    ]);
    let cursor_binding = Digest::canonical(&("agents_received", &binding))
        .map_err(Error::from)?
        .to_string();
    let after = query
        .cursor
        .map(|c| crate::tickets::open_page(c, &cursor_binding, now, cursor_key))
        .transpose()
        .map_err(|_| ReadError::Rule("CURSOR_RESET", json!({})))?
        .unwrap_or(0);

    let statement = format!("WITH boundary AS (
            SELECT d.project_id,m.task_id,m.created_at,d.id
            FROM checklist.deliveries d JOIN checklist.messages m
              ON m.project_id=d.project_id AND m.id=d.message_id
            WHERE d.recipient_session_id=$1 AND d.project_id::text=ANY($2) AND d.storage_order=$4
         ) SELECT d.storage_order,jsonb_build_object(
         'project_id',m.project_id,'task_id',m.task_id,'task_key',t.key,'status_category',st.category,
         'message_id',m.id,'sender',jsonb_build_object('id',m.author,'session_id',m.author_session_id,
          'display_name',CASE WHEN m.author_kind='owner' THEN 'You' ELSE COALESCE(sender.details->>'label',m.author) END),
         'origin',m.origin,'kind',m.kind,'created_at',m.created_at,'delivery_id',d.id,
         'recipient_generation',d.recipient_generation::text,'state',d.state,'external_outcome',d.external_outcome,
         'delivery_created_at',d.created_at,'delivery_updated_at',d.updated_at,'acknowledged_at',d.acknowledged_at),
         left(m.body,8193), octet_length(m.body)
         {RECEIVED_JOIN} AND ($4=0 OR EXISTS (
            SELECT 1 FROM boundary b WHERE d.project_id COLLATE \"C\">b.project_id COLLATE \"C\"
              OR d.project_id=b.project_id AND
                ((b.task_id IS NULL AND m.task_id IS NOT NULL) OR m.task_id COLLATE \"C\">b.task_id COLLATE \"C\"
                 OR m.task_id IS NOT DISTINCT FROM b.task_id
                    AND (m.created_at<b.created_at OR (m.created_at=b.created_at AND d.id COLLATE \"C\">b.id COLLATE \"C\")))))
         ORDER BY d.project_id COLLATE \"C\",m.task_id COLLATE \"C\" NULLS FIRST,
             m.created_at DESC,d.id COLLATE \"C\" LIMIT $3");
    let mut rows = sqlx::query_as::<_, (i64, Value, String, i32)>(sqlx::AssertSqlSafe(statement))
        .bind(query.session)
        .bind(&projects)
        .bind(limit + 1)
        .bind(after)
        .fetch_all(db)
        .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = rows
        .last()
        .filter(|_| more)
        .map(|(position, _, _, _)| {
            crate::tickets::seal_page(*position, &cursor_binding, now, cursor_key)
        })
        .transpose()?;
    let records: Vec<_> = rows
        .into_iter()
        .map(|(_, mut row, body, len)| {
            let (body, cut) = preview(&body, 8192);
            row["body_preview"] = json!(body);
            row["body_truncated"] = json!(cut || len as usize > body.len());
            row["thread_closed"] =
                json!(row["status_category"].as_str().is_some_and(closed_status));
            row["received"] = json!(explicitly_received(
                row["state"].as_str().unwrap_or_default(),
                row["acknowledged_at"].is_string()
            ));
            row
        })
        .collect();
    let data =
        json!({"items":records,"has_more":more,"next_cursor":next,"send_target":send_target});
    let etag = crate::projects::resource_etag(
        &binding,
        "agents_received",
        query.project,
        &json!({"boundary":after}),
        &data,
        Some(&cursor_binding),
    )?;
    Ok(ReceivedPage {
        view: ResourceView { data, etag },
    })
}

pub async fn received_body<P>(
    db: &mut PgConnection,
    owner: &Subject,
    session: &str,
    project: &str,
    message: &str,
    reserve: impl FnOnce(usize) -> Option<P>,
) -> Result<(String, P), ReadError> {
    const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
    let grants = owner_coverage(db, owner, session, Some(project)).await?;
    let projects: Vec<_> = grants.iter().map(|p| p.0.as_str()).collect();
    let statement = format!(
        "SELECT octet_length(m.body) {RECEIVED_JOIN} AND m.id=$3 LIMIT 1"
    );
    let length: i32 = sqlx::query_scalar(sqlx::AssertSqlSafe(statement))
        .bind(session)
        .bind(&projects)
        .bind(message)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let length = usize::try_from(length).map_err(|_| Error::Conflict)?;
    if length > MAX_BODY_BYTES {
        return Err(ReadError::Rule("FILE_TOO_LARGE", json!({"limit_bytes":MAX_BODY_BYTES})));
    }
    let permit = reserve(length).ok_or_else(|| ReadError::Rule("PROJECTION_BUSY", json!({})))?;
    let body = sqlx::query_scalar(
        "SELECT body FROM checklist.messages WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(message)
    .fetch_one(db)
    .await?;
    Ok((body, permit))
}

/// Request details are an owner surface. The registry checks the exact project grant.
pub async fn request_get(
    db: &mut PgConnection,
    caller: &Subject,
    project: &str,
    request: &str,
) -> Result<Value, ReadError> {
    if caller.audience() != Audience::Owner {
        return Err(Error::Unauthorized.into());
    }
    Ok(super::requests::view(db, project, request).await?)
}
