//! Indexed, partition-pruned event and message hydration queries for `changes_list` (CL-642).

use super::scope::ResolvedScope;
use crate::activity::Coverage;
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub(super) struct RawEvent {
    pub(super) seq: i64,
    pub(super) id: String,
    pub(super) project_id: String,
    pub(super) entity_id: String,
    pub(super) entity_kind: String,
    pub(super) actor: String,
    pub(super) kind: String,
    pub(super) occurred_at: String,
    pub(super) occurred_epoch: i64,
    pub(super) payload: Value,
}

#[derive(Clone, Debug)]
pub(super) struct MessageMeta {
    pub(super) id: String,
    pub(super) origin: String,
    pub(super) kind: String,
    pub(super) requires_action: bool,
    pub(super) task_id: Option<String>,
    pub(super) triage_id: Option<String>,
    pub(super) body_excerpt: String,
}

#[derive(Default)]
pub(super) struct HydratedContext {
    pub(super) messages: BTreeMap<String, MessageMeta>,
    pub(super) subjects: BTreeMap<String, Value>,
}

pub(super) struct EventFetch<'a> {
    pub(super) project: &'a str,
    pub(super) entity_ids: &'a [String],
    pub(super) after_seq: i64,
    pub(super) head_seq: i64,
    pub(super) min_at: &'a str,
    pub(super) max_at: &'a str,
    pub(super) owner: bool,
    pub(super) session: &'a str,
    pub(super) generation: i64,
    pub(super) limit: i64,
}

pub(super) async fn fetch_scoped_events(
    db: &mut PgConnection,
    resolved: &ResolvedScope,
    coverage: &Coverage,
    bounds: (i64, i64, &str, &str, i64),
) -> Result<(Vec<RawEvent>, HydratedContext), ReadError> {
    let (after_seq, head_seq, min_at, max_at, raw_limit) = bounds;
    let mut all_rows = Vec::new();
    let mut hydrated = HydratedContext::default();
    for target in &resolved.per_project {
        let rows = fetch_project_events(
            db,
            &EventFetch {
                project: &target.project_id,
                entity_ids: &target.entity_ids,
                after_seq,
                head_seq,
                min_at,
                max_at,
                owner: coverage.owner(),
                session: coverage.subject.issuer_id(),
                generation: coverage.subject.generation(),
                limit: raw_limit,
            },
        )
        .await?;
        let part = hydrate_context(db, &target.project_id, &rows).await?;
        hydrated.messages.extend(part.messages);
        hydrated.subjects.extend(part.subjects);
        all_rows.extend(rows);
    }
    all_rows.sort_by_key(|row| row.seq);
    all_rows.truncate(raw_limit as usize);
    Ok((all_rows, hydrated))
}

type EventRow = (i64, String, String, String, String, String, String, String, i64, Value);

pub(super) async fn fetch_project_events(
    db: &mut PgConnection,
    req: &EventFetch<'_>,
) -> Result<Vec<RawEvent>, ReadError> {
    if req.entity_ids.is_empty() || req.after_seq >= req.head_seq {
        return Ok(Vec::new());
    }
    let rows: Vec<EventRow> = sqlx::query_as(
        "SELECT e.seq, e.id::text, e.project_id::text, COALESCE(e.entity_id::text,''),
                    COALESCE(e.entity_kind,''), e.actor::text, e.kind,
                    to_char(e.occurred_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                    floor(EXTRACT(EPOCH FROM e.occurred_at))::bigint,
                    e.payload
             FROM checklist.events e
             WHERE e.project_id=$1
               AND e.entity_id=ANY($2::text[])
               AND e.seq>$3 AND e.seq<=$4
               AND e.occurred_at>=$5::timestamptz
               AND e.occurred_at<=$6::timestamptz
               AND CASE e.visibility
                   WHEN 'project' THEN true
                   WHEN 'owner' THEN $7
                   WHEN 'session' THEN $7 OR e.visibility_key=$8
                   WHEN 'conversation' THEN $7 OR EXISTS (
                       SELECT 1 FROM checklist.conversation_participants c
                       WHERE c.project_id=e.project_id AND c.conversation_id=e.visibility_key
                         AND c.session_id=$8 AND c.generation=$9)
                   ELSE false END
             ORDER BY e.seq ASC
             LIMIT $10",
    )
    .bind(req.project)
    .bind(req.entity_ids)
    .bind(req.after_seq)
    .bind(req.head_seq)
    .bind(req.min_at)
    .bind(req.max_at)
    .bind(req.owner)
    .bind(req.session)
    .bind(req.generation)
    .bind(req.limit)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(row_to_raw_event).collect())
}

fn row_to_raw_event(
    (seq, id, project_id, entity_id, entity_kind, actor, kind, occurred_at, occurred_epoch, payload): EventRow,
) -> RawEvent {
    RawEvent {
        seq,
        id,
        project_id,
        entity_id,
        entity_kind,
        actor,
        kind,
        occurred_at,
        occurred_epoch,
        payload,
    }
}

pub(super) async fn hydrate_context(
    db: &mut PgConnection,
    project: &str,
    rows: &[RawEvent],
) -> Result<HydratedContext, ReadError> {
    let mut msg_ids = BTreeSet::new();
    let mut task_ids = BTreeSet::new();
    let mut triage_ids = BTreeSet::new();
    for row in rows {
        if row.entity_kind == "message" || row.kind == "message_saved" {
            msg_ids.insert(row.entity_id.clone());
        }
        if let Some(mid) = row.payload["message_id"].as_str() {
            msg_ids.insert(mid.to_owned());
        }
        if let Some(tid) = row.payload["task_id"].as_str() {
            task_ids.insert(tid.to_owned());
        }
        if let Some(trid) = row.payload["triage_id"].as_str() {
            triage_ids.insert(trid.to_owned());
        }
    }
    let mut ctx = HydratedContext::default();
    if !msg_ids.is_empty() {
        hydrate_messages(db, project, msg_ids, &mut task_ids, &mut triage_ids, &mut ctx.messages)
            .await?;
    }
    hydrate_subjects(db, project, &task_ids, &triage_ids, &mut ctx.subjects).await?;
    Ok(ctx)
}

async fn hydrate_messages(
    db: &mut PgConnection,
    project: &str,
    msg_ids: BTreeSet<String>,
    task_ids: &mut BTreeSet<String>,
    triage_ids: &mut BTreeSet<String>,
    out: &mut BTreeMap<String, MessageMeta>,
) -> Result<(), ReadError> {
    let list: Vec<String> = msg_ids.into_iter().collect();
    type MsgRow = (String, String, String, bool, Option<String>, Option<String>, String);
    let mrows: Vec<MsgRow> = sqlx::query_as(
        "SELECT id::text,
                CASE origin WHEN 'owner_verified' THEN 'human_ui' ELSE origin END,
                kind, requires_action, task_id::text, triage_id::text, left(body, 240)
         FROM checklist.messages
         WHERE project_id=$1 AND id=ANY($2::text[])",
    )
    .bind(project)
    .bind(&list)
    .fetch_all(&mut *db)
    .await?;
    for (id, origin, kind, requires_action, task_id, triage_id, body_excerpt) in mrows {
        task_ids.extend(task_id.iter().cloned());
        triage_ids.extend(triage_id.iter().cloned());
        out.insert(
            id.clone(),
            MessageMeta { id, origin, kind, requires_action, task_id, triage_id, body_excerpt },
        );
    }
    Ok(())
}

pub(super) async fn hydrate_subjects(
    db: &mut PgConnection,
    project: &str,
    task_ids: &BTreeSet<String>,
    triage_ids: &BTreeSet<String>,
    out: &mut BTreeMap<String, Value>,
) -> Result<(), ReadError> {
    let tasks: Vec<String> = task_ids.iter().cloned().collect();
    if !tasks.is_empty() {
        let rows: Vec<(String, Value)> = sqlx::query_as(
            "SELECT id::text, jsonb_build_object('kind','task','id',id,'key',key,'title',title,'project_id',project_id)
             FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2::text[])",
        ).bind(project).bind(&tasks).fetch_all(&mut *db).await?;
        out.extend(rows);
    }
    let triages: Vec<String> = triage_ids.iter().cloned().collect();
    if !triages.is_empty() {
        let rows: Vec<(String, Value)> = sqlx::query_as(
            "SELECT id::text, jsonb_build_object('kind','triage','id',id,'key',key,'title',name,'project_id',project_id)
             FROM checklist.triages WHERE project_id=$1 AND id=ANY($2::text[])",
        ).bind(project).bind(&triages).fetch_all(&mut *db).await?;
        out.extend(rows);
    }
    Ok(())
}
