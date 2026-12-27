//! Read 10: `Note` (`/v1/projects/{p}/messages/{m}`).
//! Enforces shared `visible_note.sql` FIRST; uniform 404 for every hidden/private/invalid note;
//! never emits `ETag` and never returns `304`.

use crate::{
    RecordReply, RecordScope,
    format::{
        MAX_FILES, MAX_REVISIONS, MAX_RICH_BLOCKS, clean_digest, clean_file_role, clean_id,
        clean_revision, normalize_category, opt_id, opt_non_empty,
    },
};
use checklist_domain::{
    identity::Digest,
    json_input,
    protocol::{
        PAGE_BYTES,
        dto::{FilePointer, NoteDetail, NoteParent, NoteRevision, TicketRef},
        id_valid,
    },
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

const NOTE_DETAIL_SQL: &str = concat!(
    include_str!("sql/note_detail_head.sql"),
    include_str!("../../checklist-store-core/src/readable_request.sql"),
    include_str!("sql/note_detail_mid.sql"),
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    ")"
);

const NOTE_REVISIONS_TICKET_SQL: &str = concat!(
    include_str!("sql/note_revisions_ticket_head.sql"),
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    ") ORDER BY m.created_at ASC, m.id ASC LIMIT 101"
);

const NOTE_REVISIONS_TRIAGE_SQL: &str = concat!(
    include_str!("sql/note_revisions_triage_head.sql"),
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    ") ORDER BY m.created_at ASC, m.id ASC LIMIT 101"
);

#[derive(sqlx::FromRow)]
struct NoteRow {
    id: String,
    project_id: String,
    task_id: Option<String>,
    triage_id: Option<String>,
    author: String,
    author_kind: String,
    origin: String,
    created_at: String,
    purpose: Option<String>,
    action_requested: Option<String>,
    reply_state: Option<String>,
    body: String,
    content_source: Option<String>,
    content_digest: Option<String>,
    retracted_flag: bool,
    evidence_refs: Value,
    related_json: Value,
    request_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct RevisionRow {
    id: String,
    kind: String,
    body: String,
    content_source: Option<String>,
    author: String,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct NoteFileRow {
    id: String,
    name: String,
    availability: String,
    att_sha256: Option<String>,
    object_version: Option<i64>,
    object_sha256: Option<String>,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
) -> Result<RecordReply, Error> {
    let row: NoteRow = sqlx::query_as(NOTE_DETAIL_SQL)
        .bind(scope.project)
        .bind(scope.object)
        .bind(scope.can_read_needs_you)
        .bind(scope.request_access.owner)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let (parent, parent_id) = match (&row.task_id, &row.triage_id) {
        (Some(task), None) => (NoteParent::Ticket, task.clone()),
        (None, Some(triage)) => (NoteParent::Triage, triage.clone()),
        _ => return Err(Error::NotFound),
    };
    let (revisions, more_revisions) = load_revisions(db, scope, parent, &parent_id).await?;
    let (content_json, content_verified) = verify_content(
        row.content_source.as_deref(),
        &row.body,
        row.content_digest.as_deref(),
    );
    let files = load_note_files(
        db,
        scope.project,
        row.task_id.as_deref(),
        &row.evidence_refs,
        content_json.as_deref(),
    )
    .await?;
    let detail = NoteDetail {
        id: row.id,
        project_id: row.project_id.clone(),
        parent,
        parent_id,
        author: row.author,
        origin: clean_id(Some(&row.origin), "service"),
        created_at: row.created_at,
        purpose: opt_non_empty(row.purpose.as_deref()),
        action_requested: opt_non_empty(row.action_requested.as_deref()),
        reply_state: opt_non_empty(row.reply_state.as_deref()),
        text: row.body,
        content_json,
        content_verified,
        is_own: row.author_kind == "owner",
        revision_state: derive_revision_state(&revisions, row.retracted_flag),
        revisions,
        more_revisions,
        related: parse_related(&row.related_json, &row.project_id),
        files,
        request_id: opt_id(row.request_id.as_deref()),
    };
    RecordReply::json(scope, json!({"schema_version": 1, "item": detail}), None)
}

async fn load_revisions(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    parent: NoteParent,
    parent_id: &str,
) -> Result<(Vec<NoteRevision>, bool), Error> {
    let sql = match parent {
        NoteParent::Ticket => NOTE_REVISIONS_TICKET_SQL,
        NoteParent::Triage => NOTE_REVISIONS_TRIAGE_SQL,
    };
    let rows: Vec<RevisionRow> = sqlx::query_as(sql)
        .bind(scope.project)
        .bind(scope.object)
        .bind(parent_id)
        .fetch_all(&mut *db)
        .await?;
    let more = rows.len() > MAX_REVISIONS;
    let revisions = rows
        .into_iter()
        .take(MAX_REVISIONS)
        .map(|rev| NoteRevision {
            id: rev.id,
            kind: if rev.kind == "retraction" {
                "retraction"
            } else {
                "correction"
            }
            .to_owned(),
            text: rev.body,
            content_json: sanitize_content_json(rev.content_source.as_deref()),
            author: rev.author,
            created_at: rev.created_at,
        })
        .collect();
    Ok((revisions, more))
}

async fn load_note_files(
    db: &mut PgConnection,
    project: &str,
    task_id: Option<&str>,
    evidence_refs: &Value,
    content_json: Option<&str>,
) -> Result<Vec<FilePointer>, Error> {
    let Some(task) = task_id else {
        return Ok(Vec::new());
    };
    let (ids, roles) = extract_note_file_refs(evidence_refs, content_json);
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<NoteFileRow> = sqlx::query_as(include_str!("sql/note_files.sql"))
        .bind(project)
        .bind(task)
        .bind(&ids)
        .fetch_all(&mut *db)
        .await?;
    Ok(rows
        .into_iter()
        .take(MAX_FILES)
        .map(|row| FilePointer {
            role: roles.get(&row.id).cloned(),
            attachment_id: Some(row.id),
            name: row.name,
            version: clean_revision(row.object_version),
            sha256: clean_digest(row.object_sha256.as_deref())
                .or_else(|| clean_digest(row.att_sha256.as_deref())),
            availability: clean_id(Some(&row.availability), "available"),
        })
        .collect())
}

fn extract_note_file_refs(
    evidence_refs: &Value,
    content_json: Option<&str>,
) -> (Vec<String>, BTreeMap<String, String>) {
    let mut ids = BTreeSet::new();
    let mut roles = BTreeMap::new();
    for entry in evidence_refs.as_array().into_iter().flatten() {
        let Some(id) = entry["attachment_id"]
            .as_str()
            .or_else(|| entry["artifact_id"].as_str())
            .or_else(|| entry["id"].as_str())
            .filter(|v| id_valid(v))
        else {
            continue;
        };
        ids.insert(id.to_owned());
        if let Some(role) = clean_file_role(entry["role"].as_str()) {
            roles.insert(id.to_owned(), role);
        }
    }
    collect_block_file_refs(content_json, &mut ids);
    (ids.into_iter().take(MAX_FILES).collect(), roles)
}

fn collect_block_file_refs(content_json: Option<&str>, ids: &mut BTreeSet<String>) {
    let Some(parsed) =
        content_json.and_then(|raw| json_input::decode::<Value>(raw.as_bytes()).ok())
    else {
        return;
    };
    let block_ids = parsed["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["attachment_ref"]["attachment_id"].as_str())
        .filter(|v| id_valid(v));
    ids.extend(block_ids.map(str::to_owned));
}

fn verify_content(raw: Option<&str>, body: &str, expected: Option<&str>) -> (Option<String>, bool) {
    let Some(valid_raw) = sanitize_content_json(raw) else {
        return (None, false);
    };
    let verified = expected.is_some_and(|digest| {
        serde_json::to_string(body).is_ok_and(|text| {
            let pair = format!(r#"{{"content":{valid_raw},"text":{text}}}"#);
            Digest::hash(pair.as_bytes()).to_string() == digest
        })
    });
    (Some(valid_raw), verified)
}

fn sanitize_content_json(raw: Option<&str>) -> Option<String> {
    let text = raw.filter(|t| !t.is_empty() && t.len() <= PAGE_BYTES)?;
    let parsed: Value = json_input::decode(text.as_bytes()).ok()?;
    match parsed.get("blocks") {
        Some(Value::Array(blocks)) if blocks.len() <= MAX_RICH_BLOCKS => Some(text.to_owned()),
        None => Some(text.to_owned()),
        _ => None,
    }
}

fn derive_revision_state(revisions: &[NoteRevision], retracted_flag: bool) -> Option<String> {
    if retracted_flag || revisions.iter().any(|r| r.kind == "retraction") {
        Some("retracted".to_owned())
    } else if !revisions.is_empty() {
        Some("corrected".to_owned())
    } else {
        None
    }
}

fn parse_related(value: &Value, project: &str) -> Vec<TicketRef> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            Some(TicketRef {
                id: opt_id(item["id"].as_str())?,
                project_id: project.to_owned(),
                key: opt_id(item["key"].as_str())?,
                title: item["title"].as_str().unwrap_or_default().to_owned(),
                status_name: opt_non_empty(item["status_name"].as_str())
                    .unwrap_or_else(|| "Unknown".to_owned()),
                status_category: normalize_category(item["status_category"].as_str()),
            })
        })
        .collect()
}
