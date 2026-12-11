use super::*;
use checklist_store_cursors::seal_page;
use checklist_store_tickets::{projection, raw};
pub(super) async fn hydrate(
    db: &mut PgConnection,
    units: &[Unit],
    context: &QueryContext<'_>,
    owner: bool,
) -> Result<Projected, Fault> {
    let mut tasks = Vec::new();
    let mut ordinary = Vec::new();
    let mut groups = Vec::new();
    let mut seen = HashSet::new();
    for (pid, task, group, count) in units {
        match (task, group) {
            (_, Some(group)) if seen.insert((pid, group)) => {
                groups.push(triage_summary(db, pid, group, units, *count).await?);
            }
            (Some(task), None) => ordinary.push(task.clone()),
            _ => {}
        }
        if let Some(task) = task {
            tasks.push(ticket_row(db, pid, task, context, owner).await?);
        }
    }
    Ok(Projected {
        tasks,
        ordinary,
        groups,
    })
}

async fn ticket_row(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    context: &QueryContext<'_>,
    owner: bool,
) -> Result<Value, Fault> {
    let mut value = if context.input.http_summary.is_some() {
        summary::read(db, project, task, owner).await?
    } else {
        let value = raw(db, project, task).await?;
        projection(db, project, value).await?
    };
    if !context.fields.is_empty() {
        value
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .retain(|key, _| context.fields.contains(key));
    }
    Ok(value)
}
pub(super) async fn owner(
    db: &mut PgConnection,
    context: &QueryContext<'_>,
    state: &ReadState<'_>,
    page: &SearchPage,
    projected: Projected,
    projects: &[Value],
) -> Result<Value, Fault> {
    let input = context.input;
    let ids = context.ids;
    let surface = input.surface();
    let query = input.query();
    let locale = input.locale();
    let pattern = &page.pattern;
    let SearchPage {
        scoped,
        matched,
        more,
        next,
        previous,
        query_key,
        now,
        ..
    } = page;
    let Projected {
        tasks,
        ordinary,
        groups,
    } = projected;
    let statuses = taxonomy::rows(db, ids, "status").await?;
    let tags = taxonomy::rows(db, ids, "tag").await?;
    let epics = facet_groups(db, ids, "epics").await?;
    let triages = facet_groups(db, ids, "triages").await?;
    let (outstanding,human):(i64,i64)=sqlx::query_as("SELECT
        (SELECT count(*) FROM checklist.human_requests
          WHERE project_id=ANY($1::text[]) AND state NOT IN ('answered','canceled','cancelled','superseded','resolved')),
        (SELECT count(*) FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
          WHERE t.project_id=ANY($1::text[]) AND NOT t.archived AND NOT t.trashed AND NOT t.purged
            AND COALESCE(s.category,'') NOT IN ('done','completed','canceled','cancelled')
            AND (t.assigned_owner OR t.details->>'planned_assignee'='human' OR t.details->'planned_assignee'->>'kind'='human' OR t.details->>'assignee'='human'))")
        .bind(ids)
        .fetch_one(&mut *db).await?;
    let (request_count, requests) = if surface == "overview" {
        overview(db, ids, query, pattern, locale).await?
    } else {
        (0, json!([]))
    };
    Ok(json!({"schema_version":1,"tickets_page":{
        "query_key":query_key,"content_cursor":seal_page(0,&format!("content:{}",page.binding),*now,state.key)?,
        "tasks":tasks,"scoped_count":scoped,"matched_count":matched,"has_more":more,"next_cursor":next,"previous_cursor":previous,
        "triages":groups,"ordinary_ids":ordinary,"projects":projects,"statuses":statuses,"tags":tags,"epics":epics,"filter_triages":triages,
        "outstanding_request_count":outstanding,"human_task_count":human,"overview_requests":requests,"overview_request_count":request_count,
        "service":{},
    }}))
}
async fn facet_groups(
    db: &mut PgConnection,
    ids: &[&str],
    table: &str,
) -> Result<Vec<Value>, Error> {
    let sql = match table {
        "epics" => {
            "SELECT jsonb_build_object('id',id,'project_id',project_id,'key',key,'name',name) FROM checklist.epics WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT 10001"
        }
        "triages" => {
            "SELECT jsonb_build_object('id',id,'project_id',project_id,'key',key,'name',name) FROM checklist.triages WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT 10001"
        }
        _ => return Err(Error::InvalidInput),
    };
    let data: Vec<Value> = sqlx::query_scalar(sql).bind(ids).fetch_all(db).await?;
    if data.len() > 10000 {
        return Err(Error::Conflict);
    }
    Ok(data)
}

async fn overview(
    db: &mut PgConnection,
    ids: &[&str],
    query: &str,
    pattern: &str,
    locale: &str,
) -> Result<(i64, Value), Error> {
    Ok(sqlx::query_as("WITH matching AS MATERIALIZED (
        SELECT r.storage_order,r.details || r.form || jsonb_strip_nulls(jsonb_build_object(
            'id',r.id,'project_id',r.project_id,'task_id',r.task_id,'revision',r.revision,
            'state',r.state,'blocking',r.blocking,'created_at',r.created_at,'form_revision',r.form_revision,
            'task_key',COALESCE(t.key,''),'project_name',p.name)) AS request
        FROM checklist.human_requests r JOIN checklist.projects p ON p.id=r.project_id
        LEFT JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
        WHERE r.project_id=ANY($1::text[]) AND r.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
          AND ($2='' OR checklist.ticket_contains(COALESCE(r.form->>'title',r.details->>'title','') || ' ' ||
            COALESCE(t.key,'') || ' ' || p.name,$3,$4)))
        SELECT (SELECT count(*) FROM matching),COALESCE((SELECT jsonb_agg(request ORDER BY storage_order)
            FROM (SELECT * FROM matching ORDER BY storage_order LIMIT 3) preview),'[]')").bind(ids).bind(query)
        .bind(pattern).bind(locale).fetch_one(db).await?)
}

async fn triage_summary(
    db: &mut PgConnection,
    pid: &str,
    gid: &str,
    units: &[Unit],
    matching: i64,
) -> Result<Value, Error> {
    let page_members: Vec<_> = units
        .iter()
        .filter(|(p, _, g, _)| p == pid && g.as_deref() == Some(gid))
        .filter_map(|(_, t, _, _)| t.as_deref())
        .collect();
    let mut row:Value=sqlx::query_scalar("WITH members AS (
        SELECT s.id,s.name,s.category,t.active_attempt_id FROM checklist.triage_memberships m
        JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id LEFT JOIN checklist.statuses s
        ON s.project_id=t.project_id AND s.id=t.status_id
        WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL
      ), counts AS (
        SELECT COALESCE(name,'') name,COALESCE(category,'unknown') category,count(*) count
          FROM members GROUP BY name,category
      ), holder AS (
        SELECT o.session_id,o.state,s.provider,o.details->>'actor_display' AS actor_display,
            s.authorization_generation=o.authorization_generation AND s.ended_at IS NULL AS current
        FROM checklist.triage_orchestrations o LEFT JOIN checklist.sessions s ON s.id=o.session_id
        WHERE o.project_id=$1 AND o.triage_id=$2 ORDER BY o.ended_at DESC NULLS FIRST,o.revision DESC LIMIT 1
      ), summary AS (
        SELECT count(*) total,count(DISTINCT id)=1 AS uniform,min(id) item,min(name) label,min(category) category,
            count(*) FILTER(WHERE active_attempt_id IS NOT NULL OR category='active') working FROM members
      )
      SELECT jsonb_build_object('id',g.id,'project_id',g.project_id,'revision',g.revision,'kind','triage',
        'key',g.key,'name',g.name,'purpose',COALESCE(g.details->>'purpose',''),'phase',COALESCE(g.details->>'phase',''),
        'archived',g.archived,'member_count',s.total,'status_state',CASE WHEN s.uniform THEN 'uniform' ELSE 'mixed' END,
        'status_id',CASE WHEN s.uniform THEN s.item END,'status_name',CASE WHEN s.uniform THEN s.label ELSE 'Mixed' END,
        'status_category',CASE WHEN s.uniform THEN s.category ELSE 'mixed' END,
        'member_status_counts',COALESCE((SELECT jsonb_agg(to_jsonb(c) ORDER BY
          CASE lower(c.category) WHEN 'active' THEN 0 WHEN 'in_progress' THEN 0 WHEN 'working' THEN 0
            WHEN 'review' THEN 1 WHEN 'in_review' THEN 1 WHEN 'ready' THEN 2 WHEN 'queued' THEN 3
            WHEN 'blocked' THEN 4 WHEN 'parked' THEN 5 WHEN 'draft' THEN 6
            WHEN 'done' THEN 7 WHEN 'completed' THEN 7 WHEN 'canceled' THEN 8 WHEN 'cancelled' THEN 8 ELSE 99 END,
          c.name) FROM counts c),'[]'),
        'member_working_count',s.working,'active_attention',COALESCE(h.state='active',false) OR s.working>0)
        || CASE WHEN h.state IS NOT NULL THEN jsonb_build_object('orchestration',jsonb_build_object(
             'session_id',h.session_id,'state',h.state,'provider',COALESCE(h.provider,''),'actor_display',COALESCE(h.actor_display,'')))
             ELSE '{}'::jsonb END
        || CASE WHEN h.state='active' THEN jsonb_build_object('orchestration_connection',
             CASE WHEN h.current THEN 'current' ELSE 'recovery_required' END) ELSE '{}'::jsonb END
      FROM checklist.triages g CROSS JOIN summary s LEFT JOIN holder h ON true WHERE g.project_id=$1 AND g.id=$2")
      .bind(pid).bind(gid).fetch_optional(db).await?.ok_or(Error::NotFound)?;
    row["matching_count"] = json!(matching);
    row["page_member_ids"] = json!(page_members);
    row["members_complete"] = json!(false);
    Ok(row)
}
