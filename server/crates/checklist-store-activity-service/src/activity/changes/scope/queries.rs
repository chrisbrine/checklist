//! Indexed scope-target queries for `changes_list` (CL-642, CL-716).

use super::super::hydrate::RecordKey;
use super::ProjectTargets;
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn collect_triage_targets(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    subject: &Value,
) -> Result<ProjectTargets, ReadError> {
    let task_ids: Vec<String> = sqlx::query_scalar(
        "SELECT t.id::text FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL AND NOT t.purged LIMIT 200",
    )
    .bind(project).bind(triage_id).fetch_all(&mut *db).await?;
    let mut ids = BTreeSet::from([project.to_owned(), triage_id.to_owned()]);
    ids.extend(task_ids.iter().cloned());
    let triage_msgs: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.messages
         WHERE project_id=$1 AND triage_id=$2 AND conversation_id IS NULL
         ORDER BY created_at DESC, id DESC LIMIT 200",
    )
    .bind(project).bind(triage_id).fetch_all(&mut *db).await?;
    ids.extend(triage_msgs);
    extend_task_children(db, project, &task_ids, &mut ids).await?;
    let subjects = BTreeMap::from([((project.to_owned(), triage_id.to_owned()), subject.clone())]);
    Ok(ProjectTargets { project_id: project.to_owned(), entity_ids: ids.into_iter().collect(), subjects })
}

/// Collect entity IDs across all `project_ids` for `my_work` in bounded batched queries,
/// deferring subject hydration until after global event candidate selection.
/// `session_one_current_triage_idx` caps active orchestrations to <=1 per (project, session),
/// so `SCOPE_TRIAGE_MEMBERS_SQL`'s LIMIT 200 per triage stays <=200 members per project.
pub(super) async fn collect_session_targets_batch(
    db: &mut PgConnection,
    project_ids: &[String],
    session: &str,
    generation: i64,
) -> Result<Vec<ProjectTargets>, ReadError> {
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut per_proj: BTreeMap<String, BTreeSet<String>> = project_ids
        .iter()
        .map(|p| (p.clone(), BTreeSet::from([p.clone(), session.to_owned()])))
        .collect();
    let tasks: Vec<RecordKey> = sqlx::query_as(SCOPE_SESSION_ATTEMPTS_SQL)
        .bind(session).bind(project_ids).fetch_all(&mut *db).await?;
    let mut task_pairs: BTreeSet<RecordKey> = tasks.into_iter().collect();
    let triages: Vec<RecordKey> = sqlx::query_as(SCOPE_SESSION_TRIAGES_SQL)
        .bind(project_ids).bind(session).fetch_all(&mut *db).await?;
    if !triages.is_empty() {
        let (tp, tids): (Vec<_>, Vec<_>) = triages.iter().cloned().unzip();
        let members: Vec<RecordKey> = sqlx::query_as(SCOPE_TRIAGE_MEMBERS_SQL)
            .bind(&tp).bind(&tids).fetch_all(&mut *db).await?;
        task_pairs.extend(members);
    }
    insert_entity_rows(triages, &mut per_proj);
    insert_entity_rows(task_pairs.iter().cloned().collect(), &mut per_proj);
    let dels: Vec<RecordKey> = sqlx::query_as(SCOPE_SESSION_DELIVERIES_SQL)
        .bind(session).bind(generation).bind(project_ids).fetch_all(&mut *db).await?;
    insert_entity_rows(dels, &mut per_proj);
    extend_task_children_batch(db, &task_pairs, &mut per_proj).await?;
    Ok(project_ids
        .iter()
        .filter_map(|p| {
            let ids = per_proj.remove(p)?;
            Some(ProjectTargets { project_id: p.clone(), entity_ids: ids.into_iter().collect(), subjects: BTreeMap::new() })
        })
        .collect())
}

pub(super) async fn extend_task_children(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
    ids: &mut BTreeSet<String>,
) -> Result<(), ReadError> {
    if task_ids.is_empty() {
        return Ok(());
    }
    let pairs: BTreeSet<RecordKey> = task_ids.iter().map(|t| (project.to_owned(), t.clone())).collect();
    let mut map = BTreeMap::from([(project.to_owned(), std::mem::take(ids))]);
    extend_task_children_batch(db, &pairs, &mut map).await?;
    if let Some(updated) = map.remove(project) {
        *ids = updated;
    }
    Ok(())
}

async fn extend_task_children_batch(
    db: &mut PgConnection,
    task_pairs: &BTreeSet<RecordKey>,
    per_proj: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<(), ReadError> {
    if task_pairs.is_empty() {
        return Ok(());
    }
    let (p, tasks): (Vec<_>, Vec<_>) = task_pairs.iter().cloned().unzip();
    let msgs: Vec<RecordKey> = sqlx::query_as(SCOPE_TASK_MESSAGES_SQL).bind(&p).bind(&tasks).fetch_all(&mut *db).await?;
    insert_entity_rows(msgs, per_proj);
    let reqs: Vec<RecordKey> = sqlx::query_as(SCOPE_TASK_REQUESTS_SQL).bind(&p).bind(&tasks).fetch_all(&mut *db).await?;
    insert_entity_rows(reqs, per_proj);
    let atts: Vec<RecordKey> = sqlx::query_as(SCOPE_TASK_ATTACHMENTS_SQL).bind(&p).bind(&tasks).fetch_all(&mut *db).await?;
    insert_entity_rows(atts, per_proj);
    Ok(())
}

fn insert_entity_rows(rows: Vec<RecordKey>, per_proj: &mut BTreeMap<String, BTreeSet<String>>) {
    for (proj, entity_id) in rows {
        if let Some(set) = per_proj.get_mut(&proj) {
            set.insert(entity_id);
        }
    }
}

const SCOPE_SESSION_ATTEMPTS_SQL: &str = include_str!("../sql/scope_session_attempts.sql");
const SCOPE_SESSION_TRIAGES_SQL: &str = include_str!("../sql/scope_session_triages.sql");
const SCOPE_TRIAGE_MEMBERS_SQL: &str = include_str!("../sql/scope_triage_members.sql");
const SCOPE_SESSION_DELIVERIES_SQL: &str = include_str!("../sql/scope_session_deliveries.sql");
const SCOPE_TASK_MESSAGES_SQL: &str = include_str!("../sql/scope_task_messages.sql");
const SCOPE_TASK_REQUESTS_SQL: &str = include_str!("../sql/scope_task_requests.sql");
const SCOPE_TASK_ATTACHMENTS_SQL: &str = include_str!("../sql/scope_task_attachments.sql");
