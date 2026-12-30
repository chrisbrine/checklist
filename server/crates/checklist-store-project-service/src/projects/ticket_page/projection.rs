use super::*;
use checklist_store_core::cursors::seal_page;
use checklist_store_tickets::{ProjectionFields, projected_many};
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
        if let Some(group) = group.as_deref()
            && seen_groups.insert((pid.as_str(), group))
        {
            group_order.push((pid.as_str(), group, *count));
        }
        match (group.as_deref(), task.as_deref()) {
            (Some(group), Some(task)) => {
                page_members.entry((pid.as_str(), group)).or_default().push(task);
            }
            (None, Some(task)) => ordinary.push(task.to_owned()),
            _ => {}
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
    let mut by_id = if context.input.http_summary.is_some() {
        let fields = ProjectionFields::from_selected(context.fields);
        summary::read_many(db, project, tasks, owner, fields).await?
    } else {
        projected_many(db, project, tasks, context.fields).await?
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
        let (outstanding, human): (i64, i64) =
            sqlx::query_as(include_str!("owner_counts.sql"))
                .bind(ids)
                .fetch_one(&mut *db)
                .await?;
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
    checklist_store_workspace_queries::overview_requests_preview(
        db,
        ids,
        query,
        pattern,
        locale,
        checklist_store_workspace_queries::SelectionAudience::Owner,
    )
    .await
}

async fn triage_summaries_many(
    db: &mut PgConnection,
    pid: &str,
    gids: &[&str],
) -> Result<Vec<(String, Value)>, Error> {
    if gids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(include_str!("triage_summaries.sql"))
        .bind(pid)
        .bind(gids)
        .fetch_all(db)
        .await?)
}
