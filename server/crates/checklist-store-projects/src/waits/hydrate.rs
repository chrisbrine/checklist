//! Batch metadata hydration for coordination waits (CL-651).

use super::format::{LookupMaps, RawWaitRow, SessionMeta, TicketMeta, TriageMeta};
use checklist_store_core::Error;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn hydrate_maps(db: &mut PgConnection, rows: &[RawWaitRow]) -> Result<LookupMaps, Error> {
    let refs: Vec<&RawWaitRow> = rows.iter().collect();
    hydrate_maps_refs(db, &refs).await
}

pub(super) async fn hydrate_maps_refs(
    db: &mut PgConnection,
    rows: &[&RawWaitRow],
) -> Result<LookupMaps, Error> {
    let (mut projects, mut ticket_ids, mut triage_ids, mut session_ids) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for row in rows {
        projects.insert(row.project_id.clone());
        if let Some(tid) = &row.task_id {
            ticket_ids.insert(tid.clone());
        }
        if let Some(sid) = row.details["waiter"]["session_id"].as_str() {
            session_ids.insert(sid.to_owned());
        }
        record_target_id(row, &mut ticket_ids, &mut triage_ids, &mut session_ids);
    }
    let project_vec: Vec<String> = projects.into_iter().collect();
    let tickets = load_ticket_metas(db, &project_vec, &ticket_ids.into_iter().collect::<Vec<_>>()).await?;
    let triages = load_triage_metas(db, &project_vec, &triage_ids.into_iter().collect::<Vec<_>>()).await?;
    let sessions = load_session_metas(db, &project_vec, &session_ids.into_iter().collect::<Vec<_>>()).await?;
    Ok(LookupMaps {
        tickets,
        triages,
        sessions,
    })
}

fn record_target_id(
    row: &RawWaitRow,
    tickets: &mut BTreeSet<String>,
    triages: &mut BTreeSet<String>,
    sessions: &mut BTreeSet<String>,
) {
    let Some(pid) = &row.parent_id else {
        return;
    };
    match row.details["target"]["kind"].as_str().unwrap_or("ticket") {
        "triage" => { triages.insert(pid.clone()); }
        "session" => { sessions.insert(pid.clone()); }
        _ => { tickets.insert(pid.clone()); }
    }
}

#[derive(sqlx::FromRow)]
struct RawTicketMeta {
    project_id: String,
    id: String,
    key: String,
    title: String,
    status_name: String,
    status_category: String,
    readiness: String,
    archived: bool,
    trashed: bool,
    handler_attempt_id: Option<String>,
    handler_session_id: Option<String>,
    handler_display: Option<String>,
    handler_provider: Option<String>,
    handler_generation: Option<i64>,
}

async fn load_ticket_metas(
    db: &mut PgConnection,
    projects: &[String],
    ids: &[String],
) -> Result<BTreeMap<(String, String), TicketMeta>, Error> {
    if projects.is_empty() || ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<RawTicketMeta> = sqlx::query_as(
        "SELECT t.project_id::text, t.id::text, t.key, t.title,
                s.name AS status_name, s.category AS status_category, t.readiness,
                t.archived, t.trashed, a.id::text AS handler_attempt_id,
                a.session_id::text AS handler_session_id,
                COALESCE(sess.details->>'label', sess.provider) AS handler_display,
                sess.provider AS handler_provider,
                a.authorization_generation::bigint AS handler_generation
         FROM checklist.tickets t
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         LEFT JOIN checklist.attempts a
           ON a.project_id=t.project_id AND a.id=t.active_attempt_id AND a.state='active'
         LEFT JOIN checklist.sessions sess ON sess.id=a.session_id
         WHERE t.project_id=ANY($1::text[]) AND t.id=ANY($2::text[]) AND NOT t.purged",
    )
    .bind(projects).bind(ids).fetch_all(db).await?;
    Ok(rows.into_iter().map(|r| ((r.project_id, r.id), TicketMeta {
        key: r.key, title: r.title, status_name: r.status_name, status_category: r.status_category,
        readiness: r.readiness, archived: r.archived, trashed: r.trashed,
        handler_attempt_id: r.handler_attempt_id, handler_session_id: r.handler_session_id,
        handler_display: r.handler_display, handler_provider: r.handler_provider,
        handler_generation: r.handler_generation,
    })).collect())
}

async fn load_triage_metas(
    db: &mut PgConnection,
    projects: &[String],
    ids: &[String],
) -> Result<BTreeMap<(String, String), TriageMeta>, Error> {
    if projects.is_empty() || ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<(String, String, String, String, bool, Option<String>)> = sqlx::query_as(
        "SELECT g.project_id::text, g.id::text, g.key, g.name, g.archived, o.session_id::text
         FROM checklist.triages g
         LEFT JOIN checklist.triage_orchestrations o
           ON o.project_id=g.project_id AND o.triage_id=g.id AND o.ended_at IS NULL
         WHERE g.project_id=ANY($1::text[]) AND g.id=ANY($2::text[])",
    ).bind(projects).bind(ids).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(p, id, key, name, archived, orch)| {
        ((p, id), TriageMeta { key, name, archived, orchestrator_session_id: orch })
    }).collect())
}

async fn load_session_metas(
    db: &mut PgConnection,
    projects: &[String],
    ids: &[String],
) -> Result<BTreeMap<(String, String), SessionMeta>, Error> {
    if projects.is_empty() || ids.is_empty() { return Ok(BTreeMap::new()); }
    type Row = (String, String, String, String, i64, bool, Option<String>, bool);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT g.project_id::text, s.id::text, s.provider, s.state,
                s.authorization_generation::bigint, s.ended_at IS NOT NULL,
                s.details->>'label', g.revoked_at IS NULL
         FROM checklist.sessions s
         JOIN checklist.project_grants g ON g.issuer_id=s.id
         WHERE g.project_id=ANY($1::text[]) AND s.id=ANY($2::text[])",
    ).bind(projects).bind(ids).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(p, id, provider, state, generation, ended, display, grant_active)| {
        ((p, id), SessionMeta { provider, state, authorization_generation: generation, ended, display, grant_active })
    }).collect())
}
