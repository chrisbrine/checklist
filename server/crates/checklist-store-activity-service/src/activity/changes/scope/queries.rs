//! Indexed scope-target queries for `changes_list` (CL-642).

use super::ProjectTargets;
use super::super::queries::hydrate_subjects;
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
    let member_rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT t.id::text, jsonb_build_object('kind','task','id',t.id,'key',t.key,'title',t.title,'project_id',t.project_id)
         FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL AND NOT t.purged
         LIMIT 200",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_all(&mut *db)
    .await?;
    let mut ids = BTreeSet::from([project.to_owned(), triage_id.to_owned()]);
    let mut subjects = BTreeMap::from([(triage_id.to_owned(), subject.clone())]);
    let mut task_ids = Vec::with_capacity(member_rows.len());
    for (tid, row) in member_rows {
        ids.insert(tid.clone());
        task_ids.push(tid.clone());
        subjects.insert(tid, row);
    }
    let triage_msgs: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.messages
         WHERE project_id=$1 AND triage_id=$2 AND conversation_id IS NULL
         ORDER BY created_at DESC, id DESC LIMIT 200",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_all(&mut *db)
    .await?;
    ids.extend(triage_msgs);
    extend_task_children(db, project, &task_ids, &mut ids).await?;
    Ok(ProjectTargets {
        project_id: project.to_owned(),
        entity_ids: ids.into_iter().collect(),
        subjects,
    })
}

pub(super) async fn collect_session_targets(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    generation: i64,
) -> Result<ProjectTargets, ReadError> {
    let mut task_set = collect_session_tasks(db, project, session).await?;
    let triage_list = collect_session_triages(db, project, session, &mut task_set).await?;
    let delivery_msgs: Vec<String> = sqlx::query_scalar(
        "SELECT message_id::text FROM checklist.deliveries
         WHERE recipient_session_id=$1 AND recipient_generation=$2 AND project_id=$3
         ORDER BY created_at DESC, id DESC LIMIT 200",
    )
    .bind(session)
    .bind(generation)
    .bind(project)
    .fetch_all(&mut *db)
    .await?;
    let task_list: Vec<String> = task_set.iter().cloned().collect();
    let mut ids = BTreeSet::from([project.to_owned(), session.to_owned()]);
    ids.extend(task_set);
    ids.extend(triage_list.iter().cloned());
    ids.extend(delivery_msgs);
    extend_task_children(db, project, &task_list, &mut ids).await?;
    let mut subjects = BTreeMap::new();
    let task_set_ids: BTreeSet<String> = task_list.into_iter().collect();
    let triage_set_ids: BTreeSet<String> = triage_list.into_iter().collect();
    hydrate_subjects(db, project, &task_set_ids, &triage_set_ids, &mut subjects).await?;
    Ok(ProjectTargets {
        project_id: project.to_owned(),
        entity_ids: ids.into_iter().collect(),
        subjects,
    })
}

async fn collect_session_tasks(
    db: &mut PgConnection,
    project: &str,
    session: &str,
) -> Result<BTreeSet<String>, ReadError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT task_id::text FROM checklist.attempts
         WHERE session_id=$1 AND project_id=$2
         GROUP BY task_id
         ORDER BY bool_or(state='active') DESC, max(started_at) DESC NULLS LAST
         LIMIT 100",
    )
    .bind(session)
    .bind(project)
    .fetch_all(&mut *db)
    .await?;
    Ok(rows.into_iter().collect())
}

async fn collect_session_triages(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    task_set: &mut BTreeSet<String>,
) -> Result<Vec<String>, ReadError> {
    let triages: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT triage_id::text FROM checklist.triage_orchestrations
         WHERE project_id=$1 AND session_id=$2 AND ended_at IS NULL LIMIT 50",
    )
    .bind(project)
    .bind(session)
    .fetch_all(&mut *db)
    .await?;
    if !triages.is_empty() {
        let members: Vec<String> = sqlx::query_scalar(
            "SELECT task_id::text FROM checklist.triage_memberships
             WHERE project_id=$1 AND triage_id=ANY($2::text[]) AND exited_at IS NULL LIMIT 200",
        )
        .bind(project)
        .bind(&triages)
        .fetch_all(&mut *db)
        .await?;
        task_set.extend(members);
    }
    Ok(triages)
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
    let msgs: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.messages
         WHERE project_id=$1 AND task_id=ANY($2::text[]) AND conversation_id IS NULL
         ORDER BY created_at DESC, id DESC LIMIT 400",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(&mut *db)
    .await?;
    ids.extend(msgs);
    let reqs: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.human_requests
         WHERE project_id=$1 AND task_id=ANY($2::text[])
         ORDER BY created_at DESC, id DESC LIMIT 200",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(&mut *db)
    .await?;
    ids.extend(reqs);
    let atts: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.attachments
         WHERE project_id=$1 AND task_id=ANY($2::text[])
         ORDER BY created_at DESC NULLS LAST, id DESC LIMIT 200",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(&mut *db)
    .await?;
    ids.extend(atts);
    Ok(())
}
