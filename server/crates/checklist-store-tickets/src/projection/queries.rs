use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

pub(super) async fn read_tags_many(
    db: &mut PgConnection,
    p: &str,
    ids: &[&str],
) -> Result<HashMap<String, Vec<Value>>, Error> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT ticket_id::text, tag FROM (
            SELECT link.ticket_id, to_jsonb(g)-'storage_order' AS tag,
                row_number() OVER (PARTITION BY link.ticket_id ORDER BY g.storage_order) AS rn
            FROM checklist.ticket_tags link
            JOIN checklist.tags g ON g.project_id=link.project_id AND g.id=link.tag_id
            WHERE link.project_id=$1 AND link.ticket_id=ANY($2::text[])
        ) ranked WHERE rn<=1001 ORDER BY ticket_id, rn",
    )
    .bind(p)
    .bind(ids)
    .fetch_all(db)
    .await?;
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for (task_id, tag) in rows {
        let entry = grouped.entry(task_id).or_default();
        entry.push(tag);
        if entry.len() > 1000 {
            return Err(Error::Conflict);
        }
    }
    Ok(grouped)
}

pub(super) async fn triage_attention_many(
    db: &mut PgConnection,
    p: &str,
    ids: &[&str],
) -> Result<HashSet<String>, Error> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows: Vec<String> = sqlx::query_scalar(
        "WITH member_triages AS (
            SELECT m.task_id, g.id AS triage_id
            FROM checklist.triage_memberships m
            JOIN checklist.triages g ON g.project_id=m.project_id AND g.id=m.triage_id
            WHERE m.project_id=$1 AND m.task_id=ANY($2::text[])
              AND m.exited_at IS NULL AND NOT g.archived
        ), hot_triages AS (
            SELECT dt.triage_id FROM (SELECT DISTINCT triage_id FROM member_triages) dt
            WHERE EXISTS(
                SELECT 1 FROM checklist.triage_orchestrations o
                WHERE o.project_id=$1 AND o.triage_id=dt.triage_id AND o.ended_at IS NULL AND o.state='active'
            ) OR EXISTS(
                SELECT 1 FROM checklist.triage_memberships n
                JOIN checklist.tickets t ON t.project_id=n.project_id AND t.id=n.task_id
                LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
                WHERE n.project_id=$1 AND n.triage_id=dt.triage_id AND n.exited_at IS NULL
                  AND (t.active_attempt_id IS NOT NULL OR s.category='active')
            )
        )
        SELECT mt.task_id::text FROM member_triages mt JOIN hot_triages ht ON ht.triage_id=mt.triage_id",
    )
    .bind(p)
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

pub(super) async fn status_reason_many(
    db: &mut PgConnection,
    p: &str,
    tasks: &[Value],
    ids: &[&str],
) -> Result<HashMap<String, Value>, Error> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let status_ids: Vec<Option<&str>> = tasks.iter().map(|t| t["status_id"].as_str()).collect();
    let categories: Vec<Option<&str>> = tasks
        .iter()
        .map(|t| t["status_category"].as_str())
        .collect();
    // Only the latest status boundary can supply a current explanation.
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT t.task_id, jsonb_build_object('text',e.payload->>'reason','actor',e.actor,
            'actor_display',COALESCE(e.payload->>'actor_display',
                CASE WHEN e.owner_proof_id IS NOT NULL THEN 'You' ELSE 'Agent' END),
            'at',e.occurred_at)
         FROM unnest($2::text[],$3::text[],$4::text[]) AS t(task_id,status_id,status_category)
         CROSS JOIN LATERAL (
            SELECT actor,kind,occurred_at,payload,owner_proof_id FROM checklist.events
            WHERE project_id=$1 AND entity_id=t.task_id AND kind IN (
                'task_transitioned','status_changed','status_remapped','work_claimed','work_released',
                'work_submitted','claim_revoked','work_released_native_closure','review_requested',
                'review_reject','human_approval_reject','task_completed')
            ORDER BY seq DESC LIMIT 1
         ) e
         WHERE length(btrim(e.payload->>'reason'))>0
           AND (CASE WHEN e.payload ? 'to_status_id' THEN e.payload->>'to_status_id'=t.status_id
                     WHEN e.kind='work_released' THEN t.status_category IN ('queued','review') ELSE true END)",
    )
    .bind(p)
    .bind(ids)
    .bind(&status_ids)
    .bind(&categories)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}
