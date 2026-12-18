use super::{
    pages::{Rows, Window},
    *,
};
use checklist_store_project_service::projects::ticket_page::{
    BrowserUnits, TicketCursor, browser_ticket_counts, browser_ticket_units,
};
use std::collections::HashMap;

mod sections;

pub(super) use sections::section;

const MAX_INLINE_FACETS: usize = 500;

pub(super) async fn page(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Rows, Error> {
    if let Some(ids) = scope.query.ticket_ids() {
        return delta_page(db, scope, &ids).await;
    }
    let cursor = window
        .cursor_bytes
        .as_deref()
        .map(TicketCursor::from_bytes)
        .transpose()?;
    let BrowserUnits {
        scoped,
        matched,
        units,
        categories,
    } = browser_ticket_units(db, &scope.ids, scope.query, cursor.as_ref()).await?;
    let (rows, keys) = hydrate_units(db, units).await?;
    let skip_facets = window.cursor_bytes.is_some() || scope.query.skip_facets();
    let facets_value = if skip_facets {
        empty_facets()
    } else {
        inline_facets(db, &scope.ids).await?
    };
    let metadata = json!({
        "counts": {
            "scoped": scoped.to_string(),
            "matched": matched.to_string(),
            "categories": categories,
        },
        "facets": facets_value,
    });
    Ok(Rows {
        rows,
        metadata,
        keys: Some(keys),
    })
}

async fn hydrate_units(
    db: &mut PgConnection,
    units: Vec<checklist_store_project_service::projects::ticket_page::KeyedUnit>,
) -> Result<(Vec<Value>, Vec<Vec<u8>>), Error> {
    let ticket_keys: Vec<(&str, &str)> = units
        .iter()
        .filter_map(|u| u.id.as_deref().map(|id| (u.project_id.as_str(), id)))
        .collect();
    let triage_keys: Vec<(&str, &str)> = units
        .iter()
        .filter_map(|u| {
            u.id.is_none()
                .then(|| u.group_id.as_deref().map(|id| (u.project_id.as_str(), id)))
                .flatten()
        })
        .collect();
    let mut tickets = summary_many(db, &ticket_keys).await?;
    let mut triages = projects::triage_many(db, &triage_keys).await?;
    let mut rows = Vec::with_capacity(units.len());
    let mut keys = Vec::with_capacity(units.len());
    for unit in units {
        keys.push(unit.cursor.to_bytes()?);
        let entry = if let Some(task) = unit.id {
            let summary = tickets
                .remove(&(unit.project_id, task))
                .ok_or(Error::NotFound)?;
            json!({"kind": "ticket", "ticket": summary})
        } else {
            let triage_id = unit.group_id.ok_or(Error::Conflict)?;
            let triage = triages
                .remove(&(unit.project_id, triage_id))
                .ok_or(Error::NotFound)?;
            json!({"kind": "triage", "triage": triage})
        };
        rows.push(typed!(TicketUnit, entry)?);
    }
    Ok((rows, keys))
}

async fn delta_page(db: &mut PgConnection, scope: &Scope<'_>, ids: &[&str]) -> Result<Rows, Error> {
    let summaries = summary_by_ids(db, &scope.ids, ids).await?;
    let mut rows = Vec::with_capacity(summaries.len());
    for summary in summaries {
        rows.push(typed!(
            TicketUnit,
            json!({"kind": "ticket", "ticket": summary})
        )?);
    }
    let (scoped, categories) = browser_ticket_counts(db, &scope.ids, scope.query).await?;
    let matched = rows.len() as i64;
    let metadata = json!({
        "counts": {
            "scoped": scoped.max(matched).to_string(),
            "matched": matched.to_string(),
            "categories": categories,
        },
        "facets": empty_facets(),
    });
    Ok(Rows {
        rows,
        metadata,
        keys: None,
    })
}

fn empty_facets() -> Value {
    json!({"statuses": [], "tags": [], "epics": [], "triages": []})
}

async fn inline_facets(db: &mut PgConnection, ids: &[&str]) -> Result<Value, Error> {
    let (statuses, tags) = projects::inline_taxonomy(db, ids, MAX_INLINE_FACETS).await?;
    let epics = bounded_facets(db, ids, "epics").await?;
    let triages = bounded_facets(db, ids, "triages").await?;
    Ok(json!({
        "statuses": statuses,
        "tags": tags,
        "epics": epics,
        "triages": triages,
    }))
}

async fn bounded_facets(
    db: &mut PgConnection,
    ids: &[&str],
    table: &str,
) -> Result<Vec<Value>, Error> {
    let query = format!(
        "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name)
        FROM checklist.{table} WHERE project_id=ANY($1::text[])
        ORDER BY storage_order LIMIT $2"
    );
    let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(ids)
        .bind(MAX_INLINE_FACETS as i64)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(|row| typed!(Facet, row)).collect()
}

pub(super) async fn triage_members(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    window: &Window,
) -> Result<Vec<Value>, Error> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT t.id::text FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
         JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
         ORDER BY CASE s.category WHEN 'active' THEN 0 WHEN 'review' THEN 1 WHEN 'queued' THEN 2
            WHEN 'blocked' THEN 3 WHEN 'parked' THEN 4 WHEN 'done' THEN 5 ELSE 6 END,
            t.sort_order,t.storage_order LIMIT $3 OFFSET $4",
    )
    .bind(project)
    .bind(triage)
    .bind(window.fetch())
    .bind(window.offset)
    .fetch_all(&mut *db)
    .await?;
    let keys: Vec<(&str, &str)> = ids.iter().map(|id| (project, id.as_str())).collect();
    let mut map = summary_many(db, &keys).await?;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.push(
            map.remove(&(project.to_owned(), id))
                .ok_or(Error::NotFound)?,
        );
    }
    Ok(rows)
}

const SUMMARY_PROJECTION: &str = "jsonb_build_object('id',t.id,'project_id',t.project_id,'key',t.key,'title',t.title,
          'revision',t.revision::text,'status_id',s.id,'status_name',s.name,
          'status_category',CASE WHEN t.readiness='draft' AND s.category='queued' THEN 'draft'
             WHEN s.category IN ('in_progress','working') THEN 'active'
             WHEN s.category='in_review' THEN 'review' WHEN s.category='completed' THEN 'done'
             WHEN s.category='cancelled' THEN 'canceled' ELSE s.category END,
          'kind',t.kind,'readiness',t.readiness,'priority',t.priority,'epic_id',t.epic_id,
          'triage_id',m.triage_id,'archived',t.archived,'updated_at',t.updated_at,'order',t.sort_order::text,
          'planned_assignee',CASE WHEN t.assigned_owner THEN 'Owner' WHEN plan.id IS NOT NULL
             THEN COALESCE(plan.details->>'label','Agent') ELSE t.details->'planned_assignee'->>'label' END,
          'actual_assignee',CASE WHEN worker.id IS NOT NULL THEN COALESCE(worker.details->>'label','Agent') END,
          'waiting_for_resource',left(live.wait,200),'active_progress',left(live.progress,200),
          'active_progress_truncated',length(live.progress)>200,
          'tags',COALESCE(tags.list,'[]'::jsonb))";

const SUMMARY_JOINS: &str = "JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
         LEFT JOIN checklist.triage_memberships m
           ON (m.project_id,m.task_id)=(t.project_id,t.id) AND m.exited_at IS NULL
         LEFT JOIN checklist.attempts a
           ON (a.project_id,a.task_id,a.id)=(t.project_id,t.id,t.active_attempt_id) AND a.state='active'
         LEFT JOIN checklist.sessions plan ON plan.id=t.assigned_session_id
         LEFT JOIN checklist.sessions worker ON worker.id=a.session_id
         CROSS JOIN LATERAL (SELECT
           nullif(btrim(regexp_replace(a.details->>'waiting_for_resource','\\s+',' ','g')),'') AS wait,
           nullif(btrim(regexp_replace(a.details->>'progress','\\s+',' ','g')),'') AS progress) live
         LEFT JOIN LATERAL (
           SELECT jsonb_agg(jsonb_build_object('id',g.id,'name',g.name,'color',g.color) ORDER BY g.sort_order,g.id) AS list
           FROM checklist.ticket_tags link
           JOIN checklist.tags g ON (g.project_id,g.id)=(link.project_id,link.tag_id)
           WHERE link.project_id=t.project_id AND link.ticket_id=t.id
         ) tags ON true";

async fn summary_many(
    db: &mut PgConnection,
    keys: &[(&str, &str)],
) -> Result<HashMap<(String, String), Value>, Error> {
    let sql = format!(
        "SELECT t.project_id,t.id,{SUMMARY_PROJECTION}
         FROM unnest($1::text[],$2::text[]) WITH ORDINALITY AS req(project_id,id,ord)
         JOIN checklist.tickets t ON (t.project_id,t.id)=(req.project_id,req.id)
         {SUMMARY_JOINS}
         WHERE NOT t.trashed AND NOT t.purged
         ORDER BY req.ord"
    );
    keyed_batch(db, keys, sql, |row| typed!(TicketSummary, row)).await
}

async fn summary_by_ids(
    db: &mut PgConnection,
    projects: &[&str],
    ids: &[&str],
) -> Result<Vec<Value>, Error> {
    if projects.is_empty() || ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {SUMMARY_PROJECTION}
         FROM unnest($2::text[]) WITH ORDINALITY AS req(id,ord)
         JOIN checklist.tickets t ON t.project_id=ANY($1::text[]) AND t.id=req.id
         {SUMMARY_JOINS}
         WHERE NOT t.trashed AND NOT t.purged
         ORDER BY req.ord,t.project_id
         LIMIT $3"
    );
    let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(projects)
        .bind(ids)
        .bind(browser_protocol::MAX_ROWS as i64)
        .fetch_all(db)
        .await?;
    rows.into_iter()
        .map(|row| typed!(TicketSummary, row))
        .collect()
}

async fn summary(db: &mut PgConnection, p: &str, t: &str) -> Result<Value, Error> {
    summary_many(db, &[(p, t)])
        .await?
        .remove(&(p.to_owned(), t.to_owned()))
        .ok_or(Error::NotFound)
}

pub(super) async fn detail(db: &mut PgConnection, p: &str, t: &str) -> Result<Value, Error> {
    let summary = summary(db, p, t).await?;
    let (brief, acceptance, evidence): (String, Value, Option<Value>) = sqlx::query_as(
        "SELECT COALESCE(t.brief,''),COALESCE((SELECT jsonb_agg(jsonb_build_object(
           'id',COALESCE(item->>'id',n::text),'text',COALESCE(item->>'text',item->>'title',
                item->>'description',CASE WHEN jsonb_typeof(item)='string' THEN item #>> '{}' END,'')) ORDER BY n)
           FROM jsonb_array_elements(CASE WHEN jsonb_typeof(t.details->'acceptance')='array'
                THEN t.details->'acceptance' ELSE '[]'::jsonb END) WITH ORDINALITY a(item,n)),'[]'::jsonb),
           CASE WHEN m.id IS NOT NULL THEN jsonb_build_object('manifest_id',m.id,
             'sha256',encode(m.digest,'hex'),'acceptance_revision',m.acceptance_revision::text) END
         FROM checklist.tickets t LEFT JOIN checklist.manifests m ON (m.project_id,m.task_id,m.id)=(t.project_id,t.id,t.current_manifest_id)
         WHERE t.project_id=$1 AND t.id=$2",
    )
    .bind(p)
    .bind(t)
    .fetch_one(db)
    .await?;
    detail!(
        TicketDetail,
        json!({"summary":summary,"brief":brief,"acceptance":acceptance,"evidence":evidence})
    )
}
