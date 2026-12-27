use checklist_domain::protocol::{
    SourceFilter,
    dto::{enrich_source_facet, enrich_ticket_source, registered_provider_meta},
};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

pub(super) async fn read_tags_many(db: &mut PgConnection, p: &str, ids: &[&str]) -> Result<HashMap<String, Vec<Value>>, Error> {
    if ids.is_empty() { return Ok(HashMap::new()); }
    let rows: Vec<(String, Value)> = sqlx::query_as(include_str!("tags.sql")).bind(p).bind(ids).fetch_all(db).await?;
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for (task_id, tag) in rows {
        let entry = grouped.entry(task_id).or_default();
        entry.push(tag);
        if entry.len() > 1000 { return Err(Error::Conflict); }
    }
    Ok(grouped)
}

pub(super) async fn triage_attention_many(db: &mut PgConnection, p: &str, ids: &[&str]) -> Result<HashSet<String>, Error> {
    if ids.is_empty() { return Ok(HashSet::new()); }
    let rows: Vec<String> = sqlx::query_scalar(include_str!("triage_attention.sql")).bind(p).bind(ids).fetch_all(db).await?;
    Ok(rows.into_iter().collect())
}

pub async fn external_sources_many(db: &mut PgConnection, p: &str, ids: &[&str]) -> Result<HashMap<String, Value>, Error> {
    if ids.is_empty() { return Ok(HashMap::new()); }
    let projects = vec![p; ids.len()];
    let providers = registered_provider_meta();
    let rows: Vec<(String, String, Value)> = sqlx::query_as(include_str!("sources.sql")).bind(&projects).bind(ids).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(_, task_id, mut src)| { enrich_ticket_source(&mut src, &providers); (task_id, src) }).collect())
}

pub async fn external_sources_facet(db: &mut PgConnection, project_ids: &[&str]) -> Result<Vec<Value>, Error> {
    if project_ids.is_empty() { return Ok(Vec::new()); }
    let providers = registered_provider_meta();
    let mut rows: Vec<Value> = sqlx::query_scalar(include_str!("sources_facet.sql")).bind(project_ids).fetch_all(db).await?;
    for row in &mut rows { enrich_source_facet(row, &providers); }
    Ok(rows)
}

pub async fn filter_tasks_by_source(db: &mut PgConnection, project_ids: &[&str], filter: &SourceFilter) -> Result<HashSet<(String, String)>, Error> {
    if !filter.is_valid() { return Err(Error::InvalidInput); }
    if project_ids.is_empty() { return Ok(HashSet::new()); }
    let (provider, state) = (filter.provider_arg(), filter.state_arg());
    if provider == Some("none") {
        if state.is_some() { return Ok(HashSet::new()); }
        let rows: Vec<(String, String)> = sqlx::query_as(include_str!("source_unlinked.sql")).bind(project_ids).fetch_all(db).await?;
        return Ok(rows.into_iter().collect());
    }
    let rows: Vec<(String, String)> = sqlx::query_as(include_str!("source_filter.sql")).bind(project_ids).bind(provider).bind(state).fetch_all(db).await?;
    Ok(rows.into_iter().collect())
}

pub(super) async fn status_reason_many(db: &mut PgConnection, p: &str, tasks: &[Value], ids: &[&str]) -> Result<HashMap<String, Value>, Error> {
    if ids.is_empty() { return Ok(HashMap::new()); }
    let status_ids: Vec<Option<&str>> = tasks.iter().map(|t| t["status_id"].as_str()).collect();
    let categories: Vec<Option<&str>> = tasks.iter().map(|t| t["status_category"].as_str()).collect();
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
    ).bind(p).bind(ids).bind(&status_ids).bind(&categories).fetch_all(db).await?;
    Ok(rows.into_iter().collect())
}
