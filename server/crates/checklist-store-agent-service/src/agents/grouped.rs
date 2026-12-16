use super::{
    Boundary, OwnerSnapshot, Page, PageRow, ScopedSnapshot, page, received, validate_selector,
};
use checklist_domain::identity::Digest;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::{ResourceView, resource_etag};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::types::Json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupedRosterQuery {
    project_id: Option<String>,
    include_quiet: Option<bool>,
    limit: Option<u8>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewQuery {
    project_id: Option<String>,
}

const GROUPED_ROSTER_SQL: &str = concat!(
    include_str!("current_agents_select.sql"),
    " FROM checklist.agents_roster_sessions r
      JOIN checklist.projects p ON p.id=r.project_id
      JOIN checklist.session_projects sp ON sp.project_id=r.project_id AND sp.session_id=r.session_id AND sp.status='active'
      JOIN checklist.sessions s ON s.id=r.session_id ",
    include_str!("current_agents_joins.sql"),
    " WHERE r.project_id=ANY($1::text[]) AND r.is_current
        AND s.state IN ('active','connected','current') AND s.ended_at IS NULL ",
    include_str!("current_agents_work.sql"),
    " project_id,
      jsonb_agg(jsonb_build_object('kind',kind,'id',id,'key',key,'title',title,
          'status',status,'role',role,'stated_role',stated_role,
          'since',to_char(since AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
          ORDER BY since DESC NULLS LAST,kind,id,project_id) AS items
      FROM work GROUP BY session_id,project_id
    ), agent_rows AS (
      SELECT s.*,w.items,
             (w.items IS NOT NULL OR COALESCE(s.last_seen BETWEEN
                statement_timestamp()-interval '2 hours' AND statement_timestamp(),false)) AS active
      FROM session_base s
      LEFT JOIN work_arrays w ON w.session_id=s.session_id AND w.project_id=s.project_id ",
    include_str!("current_agents_projection.sql"),
    include_str!("grouped_roster.sql")
);

const SESSION_OVERVIEW_SQL: &str = concat!(
    include_str!("current_agents_select.sql"),
    " FROM checklist.sessions s
      JOIN checklist.session_projects sp ON sp.session_id=s.id AND sp.status='active'
      JOIN checklist.projects p ON p.id=sp.project_id ",
    include_str!("current_agents_joins.sql"),
    " WHERE s.id=$2 COLLATE \"C\" AND p.id=ANY($1::text[])
        AND s.state IN ('active','connected','current') AND s.ended_at IS NULL ",
    include_str!("current_agents_work.sql"),
    " NULL::text AS project_id,
      jsonb_agg(jsonb_build_object('kind',kind,'id',id,'key',key,'title',title,
          'status',status,'role',role,'stated_role',stated_role,
          'since',to_char(since AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
          ORDER BY since DESC NULLS LAST,kind,id,project_id) AS items
      FROM work GROUP BY session_id
    ), agent_rows AS (
      SELECT s.*,w.items,
             (w.items IS NOT NULL OR COALESCE(s.last_seen BETWEEN
                statement_timestamp()-interval '2 hours' AND statement_timestamp(),false)) AS active
      FROM session_base s
      LEFT JOIN work_arrays w ON w.session_id=s.session_id ",
    include_str!("current_agents_projection.sql"),
    include_str!("session_overview.sql")
);

pub async fn grouped_roster(
    auth: &impl OwnerSnapshot,
    query: &GroupedRosterQuery,
    cursor_key: &[u8; 32],
) -> Result<ResourceView, AuthError> {
    let project = query.project_id.as_deref();
    validate_selector(project)?;
    let limit = page::limit(query.limit)?;
    let quiet = query.include_quiet.unwrap_or(false);
    let ScopedSnapshot {
        mut tx,
        projects,
        binding,
    } = auth.snapshot(project).await?;
    let scope = json!([binding, "grouped_agents_roster", project, quiet, limit]);
    let page = Page::new(cursor_key, &scope, limit, query.cursor.as_deref())?;
    let (topology, Json(items)): (Value, Json<Vec<Value>>) = sqlx::query_as(GROUPED_ROSTER_SQL)
        .bind(projects)
        .bind(quiet)
        .bind(page.after().map(|point| point.project.as_str()))
        .bind(page.after().map(|point| point.id.as_str()))
        .bind(i64::from(limit) + 1)
        .fetch_one(&mut *tx)
        .await?;
    let digest = Digest::canonical(&topology).map_err(Error::from)?;
    let mut view = page.finish(digest.as_bytes(), items.into_iter().map(project_row), None)?;
    view.data = json!({"items":view.data["items"].take(),"next":view.data["next_cursor"].take()});
    tx.commit().await?;
    Ok(view)
}

fn project_row(item: Value) -> PageRow {
    PageRow {
        boundary: Boundary {
            project: item["project_name"].as_str().unwrap_or_default().to_owned(),
            id: item["project_id"].as_str().unwrap_or_default().to_owned(),
            ..Boundary::default()
        },
        item,
    }
}

pub async fn overview(
    auth: &impl OwnerSnapshot,
    session: &str,
    query: &OverviewQuery,
    cursor_key: &[u8; 32],
) -> Result<ResourceView, AuthError> {
    let project = query.project_id.as_deref();
    validate_selector(project)?;
    validate_selector(Some(session))?;
    let ScopedSnapshot {
        mut tx,
        projects,
        binding,
    } = auth.snapshot(project).await?;
    let covered: Vec<_> = projects.iter().map(String::as_str).collect();
    let mut data: Value = sqlx::query_scalar(SESSION_OVERVIEW_SQL)
        .bind(&covered)
        .bind(session)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    let received_query = received::ReceivedQuery {
        project_id: query.project_id.clone(),
        limit: None,
        cursor: None,
        message_id: None,
    };
    let received = received::received_page(
        &mut tx,
        &covered,
        &binding,
        session,
        &received_query,
        cursor_key,
    )
    .await?;
    data["received"] = received.data;
    let etag = resource_etag(
        &binding,
        "agent_session_overview",
        project,
        &json!(session),
        &data,
        Some(&received.etag),
    )?;
    tx.commit().await?;
    Ok(ResourceView { data, etag })
}
