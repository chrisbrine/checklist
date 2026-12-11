use super::{
    pages::{Rows, Window},
    *,
};
use checklist_store_project_service::projects::ticket_page::{BrowserUnits, browser_ticket_units};

mod sections;

pub(super) use sections::section;

pub(super) async fn page(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Rows, Error> {
    let BrowserUnits {
        scoped,
        matched,
        units,
        categories,
    } = browser_ticket_units(db, &scope.ids, scope.query, window.offset).await?;
    let mut rows = Vec::with_capacity(units.len());
    for (project, task, triage, _) in units {
        let unit = if let Some(task) = task {
            json!({"kind":"ticket","ticket":summary(db, &project, &task).await?})
        } else {
            json!({"kind":"triage","triage":projects::triage(db, &project, triage.as_deref().ok_or(Error::Conflict)?).await?})
        };
        rows.push(typed!(TicketUnit, unit)?);
    }
    let (statuses, tags) = projects::taxonomy(db, &scope.ids).await?;
    let epics = facets(db, &scope.ids, "epics").await?;
    let triages = facets(db, &scope.ids, "triages").await?;
    let metadata = json!({"counts":{"scoped":scoped.to_string(),"matched":matched.to_string(),"categories":categories},
        "facets":{"statuses":statuses,"tags":tags,"epics":epics,"triages":triages}});
    Ok(Rows { rows, metadata })
}

async fn facets(db: &mut PgConnection, ids: &[&str], table: &str) -> Result<Vec<Value>, Error> {
    let query = format!(
        "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name)
        FROM checklist.{table} WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT 10001"
    );
    facet_rows(db, ids, query)
        .await?
        .into_iter()
        .map(|row| typed!(Facet, row))
        .collect()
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
            t.sort_order,t.storage_order LIMIT $3 OFFSET $4")
        .bind(project).bind(triage).bind(window.fetch()).bind(window.offset).fetch_all(&mut *db).await?;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.push(summary(db, project, &id).await?);
    }
    Ok(rows)
}

async fn summary(db: &mut PgConnection, p: &str, t: &str) -> Result<Value, Error> {
    let row = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',t.id,'project_id',t.project_id,'key',t.key,'title',t.title,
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
          'tags',COALESCE((SELECT jsonb_agg(jsonb_build_object('id',g.id,'name',g.name,'color',g.color) ORDER BY g.sort_order,g.id)
              FROM checklist.ticket_tags link JOIN checklist.tags g ON (g.project_id,g.id)=(link.project_id,link.tag_id)
              WHERE link.project_id=t.project_id AND link.ticket_id=t.id),'[]'::jsonb))
         FROM checklist.tickets t JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
         LEFT JOIN checklist.triage_memberships m ON (m.project_id,m.task_id)=(t.project_id,t.id) AND m.exited_at IS NULL
         LEFT JOIN checklist.attempts a ON (a.project_id,a.task_id,a.id)=(t.project_id,t.id,t.active_attempt_id) AND a.state='active'
         LEFT JOIN checklist.sessions plan ON plan.id=t.assigned_session_id
         LEFT JOIN checklist.sessions worker ON worker.id=a.session_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.trashed AND NOT t.purged")
        .bind(p).bind(t).fetch_optional(db).await?.ok_or(Error::NotFound)?;
    typed!(TicketSummary, row)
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
         WHERE t.project_id=$1 AND t.id=$2")
        .bind(p).bind(t).fetch_one(db).await?;
    detail!(
        TicketDetail,
        json!({"summary":summary,"brief":brief,"acceptance":acceptance,"evidence":evidence})
    )
}
