use super::*;
use checklist_store_cursors::seal_page;
use checklist_store_tickets::{ProjectionFields, project_many, raw_many};
use std::collections::{BTreeMap, HashMap};

pub(super) async fn hydrate(
    db: &mut PgConnection,
    units: &[Unit],
    context: &QueryContext<'_>,
    owner: bool,
) -> Result<Projected, Fault> {
    let mut ordinary = Vec::new();
    let mut group_order = Vec::new();
    let mut seen_groups = HashSet::new();
    let mut page_members: HashMap<(&str, &str), Vec<&str>> = HashMap::new();
    let mut task_order = Vec::new();
    for (pid, task, group, count) in units {
        if let Some(group) = group.as_deref() {
            if seen_groups.insert((pid.as_str(), group)) {
                group_order.push((pid.as_str(), group, *count));
            }
            if let Some(task) = task.as_deref() {
                page_members
                    .entry((pid.as_str(), group))
                    .or_default()
                    .push(task);
            }
        } else if let Some(task) = task {
            ordinary.push(task.clone());
        }
        if let Some(task) = task.as_deref() {
            task_order.push((pid.as_str(), task));
        }
    }
    let groups = hydrate_groups(db, &group_order, &page_members).await?;
    let tasks = hydrate_tasks(db, &task_order, context, owner).await?;
    Ok(Projected {
        tasks,
        ordinary,
        groups,
    })
}

async fn hydrate_groups(
    db: &mut PgConnection,
    group_order: &[(&str, &str, i64)],
    page_members: &HashMap<(&str, &str), Vec<&str>>,
) -> Result<Vec<Value>, Fault> {
    let mut by_project: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (pid, gid, _) in group_order {
        by_project.entry(*pid).or_default().push(*gid);
    }
    let mut loaded: HashMap<(String, String), Value> = HashMap::with_capacity(group_order.len());
    for (pid, gids) in by_project {
        for (gid, row) in triage_summaries_many(db, pid, &gids).await? {
            loaded.insert((pid.to_owned(), gid), row);
        }
    }
    let mut groups = Vec::with_capacity(group_order.len());
    for (pid, gid, matching) in group_order {
        let mut row = loaded
            .remove(&((*pid).to_owned(), (*gid).to_owned()))
            .ok_or(Error::NotFound)?;
        let members = page_members
            .get(&(*pid, *gid))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        row["matching_count"] = json!(matching);
        row["page_member_ids"] = json!(members);
        row["members_complete"] = json!(false);
        groups.push(row);
    }
    Ok(groups)
}

async fn hydrate_tasks(
    db: &mut PgConnection,
    task_order: &[(&str, &str)],
    context: &QueryContext<'_>,
    owner: bool,
) -> Result<Vec<Value>, Fault> {
    let mut by_project: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut seen = HashSet::with_capacity(task_order.len());
    for (pid, tid) in task_order {
        if seen.insert((*pid, *tid)) {
            by_project.entry(*pid).or_default().push(*tid);
        }
    }
    let mut loaded: HashMap<(String, String), Value> = HashMap::with_capacity(seen.len());
    for (pid, tids) in by_project {
        for (tid, row) in project_ticket_rows(db, pid, &tids, context, owner).await? {
            loaded.insert((pid.to_owned(), tid), row);
        }
    }
    task_order
        .iter()
        .map(|(pid, tid)| {
            loaded
                .get(&((*pid).to_owned(), (*tid).to_owned()))
                .cloned()
                .ok_or_else(|| Error::NotFound.into())
        })
        .collect()
}

async fn project_ticket_rows(
    db: &mut PgConnection,
    project: &str,
    tasks: &[&str],
    context: &QueryContext<'_>,
    owner: bool,
) -> Result<HashMap<String, Value>, Fault> {
    let fields = ProjectionFields::from_selected(context.fields);
    let mut by_id = if context.input.http_summary.is_some() {
        summary::read_many(db, project, tasks, owner, fields).await?
    } else {
        let raw = raw_many(db, project, tasks).await?;
        let projected = project_many(db, project, raw.into_values().collect(), fields).await?;
        let mut map = HashMap::with_capacity(projected.len());
        for row in projected {
            let id = row["id"].as_str().ok_or(Error::Conflict)?.to_owned();
            map.insert(id, row);
        }
        map
    };
    if !context.fields.is_empty() {
        for value in by_id.values_mut() {
            value
                .as_object_mut()
                .ok_or(Error::Conflict)?
                .retain(|key, _| context.fields.contains(key));
        }
    }
    Ok(by_id)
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
    let (statuses, tags, epics, triages, outstanding, human) = if input.skip_facets() {
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), 0, 0)
    } else {
        let statuses = taxonomy::rows(db, ids, "status").await?;
        let tags = taxonomy::rows(db, ids, "tag").await?;
        let epics = facet_groups(db, ids, "epics").await?;
        let triages = facet_groups(db, ids, "triages").await?;
        let (outstanding, human): (i64, i64) = sqlx::query_as("SELECT
            (SELECT count(*) FROM checklist.human_requests
              WHERE project_id=ANY($1::text[]) AND state NOT IN ('answered','canceled','cancelled','superseded','resolved')),
            (SELECT count(*) FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
              WHERE t.project_id=ANY($1::text[]) AND NOT t.archived AND NOT t.trashed AND NOT t.purged
                AND COALESCE(s.category,'') NOT IN ('done','completed','canceled','cancelled')
                AND (t.assigned_owner OR t.details->>'planned_assignee'='human' OR t.details->'planned_assignee'->>'kind'='human' OR t.details->>'assignee'='human'))")
            .bind(ids)
            .fetch_one(&mut *db).await?;
        (statuses, tags, epics, triages, outstanding, human)
    };
    let (request_count, requests) = if surface == "overview" && !input.skip_facets() {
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
            "SELECT jsonb_build_object('id',id,'project_id',project_id,'key',key,'name',name) FROM checklist.epics WHERE project_id=ANY($1::text[]) ORDER BY archived, storage_order LIMIT 500"
        }
        "triages" => {
            "SELECT jsonb_build_object('id',id,'project_id',project_id,'key',key,'name',name) FROM checklist.triages WHERE project_id=ANY($1::text[]) ORDER BY archived, storage_order LIMIT 500"
        }
        _ => return Err(Error::InvalidInput),
    };
    Ok(sqlx::query_scalar(sql).bind(ids).fetch_all(db).await?)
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

async fn triage_summaries_many(
    db: &mut PgConnection,
    pid: &str,
    gids: &[&str],
) -> Result<Vec<(String, Value)>, Error> {
    if gids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as("WITH members AS (
        SELECT m.triage_id,s.id,s.name,s.category,t.active_attempt_id FROM checklist.triage_memberships m
        JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id LEFT JOIN checklist.statuses s
        ON s.project_id=t.project_id AND s.id=t.status_id
        WHERE m.project_id=$1 AND m.triage_id=ANY($2::text[]) AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
      ), counts AS (
        SELECT triage_id,COALESCE(name,'') name,COALESCE(category,'unknown') category,count(*) count
          FROM members GROUP BY triage_id,name,category
      ), holder AS (
        SELECT DISTINCT ON (o.triage_id) o.triage_id,o.session_id,o.state,s.provider,
            o.details->>'actor_display' AS actor_display,
            s.authorization_generation=o.authorization_generation AND s.ended_at IS NULL AS current
        FROM checklist.triage_orchestrations o LEFT JOIN checklist.sessions s ON s.id=o.session_id
        WHERE o.project_id=$1 AND o.triage_id=ANY($2::text[])
        ORDER BY o.triage_id,o.ended_at DESC NULLS FIRST,o.revision DESC
      ), summary AS (
        SELECT triage_id,count(*) total,count(DISTINCT id)=1 AS uniform,min(id) item,min(name) label,min(category) category,
            count(*) FILTER(WHERE active_attempt_id IS NOT NULL OR category='active') working
          FROM members GROUP BY triage_id
      )
      SELECT g.id::text, jsonb_build_object('id',g.id,'project_id',g.project_id,'revision',g.revision,'kind','triage',
        'key',g.key,'name',g.name,'purpose',COALESCE(g.details->>'purpose',''),'phase',COALESCE(g.details->>'phase',''),
        'archived',g.archived,'member_count',COALESCE(s.total,0),
        'status_state',CASE WHEN COALESCE(s.uniform,false) THEN 'uniform' ELSE 'mixed' END,
        'status_id',CASE WHEN COALESCE(s.uniform,false) THEN s.item END,
        'status_name',CASE WHEN COALESCE(s.uniform,false) THEN s.label ELSE 'Mixed' END,
        'status_category',CASE WHEN COALESCE(s.uniform,false) THEN s.category ELSE 'mixed' END,
        'member_status_counts',COALESCE((SELECT jsonb_agg(jsonb_build_object('name',c.name,'category',c.category,'count',c.count) ORDER BY
          CASE lower(c.category) WHEN 'active' THEN 0 WHEN 'in_progress' THEN 0 WHEN 'working' THEN 0
            WHEN 'review' THEN 1 WHEN 'in_review' THEN 1 WHEN 'ready' THEN 2 WHEN 'queued' THEN 3
            WHEN 'blocked' THEN 4 WHEN 'parked' THEN 5 WHEN 'draft' THEN 6
            WHEN 'done' THEN 7 WHEN 'completed' THEN 7 WHEN 'canceled' THEN 8 WHEN 'cancelled' THEN 8 ELSE 99 END,
          c.name) FROM counts c WHERE c.triage_id=g.id),'[]'),
        'member_working_count',COALESCE(s.working,0),
        'active_attention',COALESCE(h.state='active',false) OR COALESCE(s.working,0)>0)
        || CASE WHEN h.state IS NOT NULL THEN jsonb_build_object('orchestration',jsonb_build_object(
             'session_id',h.session_id,'state',h.state,'provider',COALESCE(h.provider,''),'actor_display',COALESCE(h.actor_display,'')))
             ELSE '{}'::jsonb END
        || CASE WHEN h.state='active' THEN jsonb_build_object('orchestration_connection',
             CASE WHEN h.current THEN 'current' ELSE 'recovery_required' END) ELSE '{}'::jsonb END
      FROM checklist.triages g LEFT JOIN summary s ON s.triage_id=g.id LEFT JOIN holder h ON h.triage_id=g.id
      WHERE g.project_id=$1 AND g.id=ANY($2::text[])")
      .bind(pid).bind(gids).fetch_all(db).await?)
}
