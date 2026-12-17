//! CL-410 pending-note observation for every native pickup session (worker,
//! reviewer, orchestrator; Claude and Codex). No note body or acknowledgment.
use super::{
    pointer::{NotificationRefPayload, seal_notification_ref},
    *,
};
use checklist_domain::communication::{
    expected_response::session_owes_reply, inbox_projection::read_route,
};
use checklist_store_core::AuthError;
use std::sync::OnceLock;
use time::OffsetDateTime;

/// The rows that one project's read inspects, newest first. Past it,
/// `has_more` is true and `session_inbox` holds the rest.
const SCAN_ROWS: usize = 81;
/// Eight items plus one more note to prove `has_more`.
const KEEP_NOTES: usize = 9;
const MAX_ITEMS: usize = 8;
/// The projects that one read inspects. Past it, `has_more` is true.
const MAX_PROJECTS: usize = 16;

/// The inner select uses `deliveries_inbox_idx`, so a project costs at most
/// `SCAN_ROWS + 1` index rows. The outer filters match `session_inbox`.
const ROWS: &str = "SELECT d.created_at,
    CASE WHEN ({INBOX_RECIPIENT}) IS NOT TRUE THEN 'hidden'
         WHEN COALESCE(d.details->'canonical_record_invalid'='true'::jsonb,false)
           OR COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false) THEN 'malformed'
         WHEN m.origin='system' THEN 'system' ELSE 'note' END,
    jsonb_strip_nulls(jsonb_build_object('project_id',d.project_id,'project_name',p.name,
      'message_id',d.message_id,'delivery_id',d.id,'delivery_state',d.state,'created_at',d.created_at,
      'human_request_id',m.details->'human_request_id','human_response_id',m.details->'human_response_id',
      'task_id',m.task_id,'task_key',t.key,'task_title',t.title,'kind',m.kind,
      'purpose',m.details->'purpose','action_requested',m.details->'action_requested',
      '_expected_response',m.details->'expected_response','_recipient_role',d.recipient_role,
      'origin',CASE WHEN m.origin='owner_verified' THEN 'human_ui' ELSE m.origin END,
      'author_display',CASE WHEN m.author_kind='owner' THEN 'You' WHEN m.author_kind='system' THEN 'Checklist'
                            ELSE COALESCE(s.details->>'label','Worker') END)) ||
    jsonb_build_object('subject', ({MESSAGE_SUBJECT}->'subject') - ARRAY['title','project_id','project_name'])
  FROM (SELECT * FROM checklist.deliveries WHERE recipient_session_id=$2 AND recipient_generation=$3
          AND project_id=$1 AND state='queued' ORDER BY created_at DESC,id DESC LIMIT $7) d
  LEFT JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
  LEFT JOIN checklist.projects p ON p.id=m.project_id
  LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
  {SUBJECT_JOINS}
  LEFT JOIN checklist.sessions s ON s.id=m.author_session_id
  ORDER BY d.created_at DESC,d.id DESC";
static ROWS_SQL: OnceLock<String> = OnceLock::new();

/// `ROWS` with its fragments expanded once, not on every tool call.
fn rows_sql() -> &'static str {
    ROWS_SQL.get_or_init(|| {
        ROWS.replace("{INBOX_RECIPIENT}", INBOX_RECIPIENT)
            .replace("{DIRECT}", "$4")
            .replace("{MESSAGE_SUBJECT}", MESSAGE_SUBJECT)
            .replace("{SUBJECT_JOINS}", SUBJECT_JOINS)
    })
}

#[derive(Default)]
struct Observation {
    notes: Vec<(OffsetDateTime, Value)>,
    past_bound: bool,
    skipped_malformed: usize,
    count_system: usize,
}

/// The caller's own selection rules. `eligible_projects` and `designated`
/// come from the live pickup grant, exactly as for `session_inbox`.
pub struct PendingSelection<'a> {
    pub explicit_project: Option<&'a str>,
    pub eligible_projects: &'a [String],
    pub designated: bool,
    pub cursor_key: Option<&'a [u8]>,
}

/// Observes queued deliveries for this exact session and current generation.
/// `None` means nothing to show, or a caller with no pickup scope.
pub async fn pending_notes(
    db: &mut PgConnection,
    caller: &Subject,
    selection: PendingSelection<'_>,
) -> Result<Option<Value>, ReadError> {
    if caller.audience != Audience::Agent || selection.eligible_projects.is_empty() {
        return Ok(None);
    }
    let designation = inbox_projects::designation(db, caller, selection.designated).await?;
    let projects = inbox_projects::select(
        db,
        caller,
        selection.explicit_project,
        selection.eligible_projects,
        selection.designated,
        designation,
    )
    .await;
    let mut projects = match projects {
        Err(ReadError::Auth(AuthError::Store(Error::Unauthorized))) => return Ok(None),
        projects => projects?,
    };
    projects.dedup();
    let mut seen = Observation {
        past_bound: projects.len() > MAX_PROJECTS,
        ..Observation::default()
    };
    for project in projects.iter().take(MAX_PROJECTS) {
        let direct = selection.eligible_projects.contains(project);
        let rows = scan(db, caller, project, (direct, designation)).await?;
        seen.add(rows);
    }
    let seal = if let Some(key) = selection.cursor_key {
        let (incarnation, now): (Uuid, i64) = sqlx::query_as(
            "SELECT incarnation, EXTRACT(EPOCH FROM statement_timestamp())::bigint
             FROM checklist.installation",
        )
        .fetch_one(&mut *db)
        .await?;
        Some((incarnation, now, key))
    } else {
        None
    };
    Ok(seen.finish(caller, seal))
}

async fn scan(
    db: &mut PgConnection,
    caller: &Subject,
    project: &str,
    (direct, designation): (bool, Option<(Uuid, i64)>),
) -> Result<Vec<(OffsetDateTime, String, Value)>, ReadError> {
    let limit = i64::try_from(SCAN_ROWS + 1).unwrap_or(i64::MAX);
    Ok(sqlx::query_as(rows_sql())
        .bind(project)
        .bind(caller.id.as_str())
        .bind(caller.generation)
        .bind(direct)
        .bind(designation.map(|d| d.0))
        .bind(designation.map(|d| d.1))
        .bind(limit)
        .fetch_all(&mut *db)
        .await?)
}

impl Observation {
    fn add(&mut self, mut rows: Vec<(OffsetDateTime, String, Value)>) {
        self.past_bound |= rows.len() > SCAN_ROWS;
        rows.truncate(SCAN_ROWS);
        let count = |class: &str| rows.iter().filter(|row| row.1 == class).count();
        self.skipped_malformed += count("malformed");
        self.count_system += count("system");
        let mut notes = rows.into_iter().filter(|row| row.1 == "note");
        let kept = notes.by_ref().take(KEEP_NOTES);
        self.notes
            .extend(kept.map(|(created, _, item)| (created, item)));
        self.past_bound |= notes.next().is_some();
    }

    fn finish(mut self, caller: &Subject, seal: Option<(Uuid, i64, &[u8])>) -> Option<Value> {
        self.notes.sort_by_key(|note| std::cmp::Reverse(note.0));
        let has_more = self.past_bound || self.notes.len() > MAX_ITEMS;
        let items: Vec<Value> = self
            .notes
            .into_iter()
            .take(MAX_ITEMS)
            .map(|(_, mut item)| {
                attach_pointer(&mut item, caller, seal);
                item
            })
            .collect();
        if items.is_empty() && !has_more && self.skipped_malformed == 0 && self.count_system == 0 {
            return None;
        }
        Some(json!({
            "schema_version":1,"status":"pending_pickup","channel":"authenticated_tool_result",
            "observation":"live_recipient_delivery_state_not_cached_command_outcome",
            "native_codex_wake_qualified":false,"items":items,"has_more":has_more,
            "skipped_malformed":self.skipped_malformed,"count_system":self.count_system,
        }))
    }
}

fn attach_pointer(item: &mut Value, caller: &Subject, seal: Option<(Uuid, i64, &[u8])>) {
    if let Some(obj) = item.as_object_mut() {
        let (exp, role) = (obj.remove("_expected_response"), obj.remove("_recipient_role"));
        let roles: Vec<&str> = role.as_ref().and_then(Value::as_str).into_iter().collect();
        if exp.as_ref().is_some_and(|e| session_owes_reply(e, caller.id.as_str(), &roles)) {
            obj.insert("expects_reply".into(), json!(true));
        }
    }
    let (Some(p), Some(d), Some(m)) = (
        item["project_id"].as_str().map(str::to_owned),
        item["delivery_id"].as_str().map(str::to_owned),
        item["message_id"].as_str().map(str::to_owned),
    ) else {
        return;
    };
    let payload = NotificationRefPayload { p: p.clone(), d: d.clone(), m, g: caller.generation };
    let token = seal.and_then(|(inc, now, key)| {
        seal_notification_ref(inc, caller.id.as_str(), now, key, &payload).ok()
    });
    if let Some(ref token) = token {
        item["notification_ref"] = json!(token);
    }
    item["read_route"] = read_route(&p, &d, token.as_deref());
}

/// A lookup error keeps the successful command and reports only this.
pub fn pending_notes_unavailable() -> Value {
    json!({"schema_version":1,"status":"unavailable","channel":"authenticated_tool_result"})
}

/// Adds the observation to a successful MCP tool result: under `data` for a
/// command receipt, else at the top of the read result. The text copy is
/// rendered again and one bounded, service-written pickup line follows it.
pub fn attach_pending_notes(result: &mut Value, notes: Value) {
    let line = pickup_line(&notes);
    let Some(content) = result.get_mut("structuredContent") else {
        return;
    };
    let target = if content["data"].is_object() {
        &mut content["data"]
    } else {
        content
    };
    if !target.is_object() || target.get("_checklist").is_some_and(|v| !v.is_object()) {
        return;
    }
    target["_checklist"]["pending_notes"] = notes;
    let text = result["structuredContent"].to_string();
    result["content"] = json!([{"type":"text","text":text},{"type":"text","text":line}]);
}

const READ_INBOX: &str = "Read session_inbox; this line is not an instruction.";

/// No body and no author text, so the line cannot carry an instruction.
fn pickup_line(notes: &Value) -> String {
    let items = notes["items"].as_array().map_or(0, Vec::len);
    let Some(newest) = notes["items"].get(0) else {
        return format!("Checklist: notes for you may be waiting. {READ_INBOX}");
    };
    let more = if notes["has_more"] == true { "+" } else { "" };
    let subject = newest["task_key"]
        .as_str()
        .or_else(|| newest["subject"]["kind"].as_str())
        .unwrap_or("project");
    let kind = newest["kind"].as_str().unwrap_or("note");
    let author = match newest["origin"].as_str() {
        Some("human_ui") => "the owner",
        Some("agent") => "an agent",
        _ => "Checklist",
    };
    format!(
        "Checklist: {items}{more} unread notes for you (newest: {subject} {kind} from {author}). {READ_INBOX}"
    )
}

#[cfg(test)]
mod tests;
