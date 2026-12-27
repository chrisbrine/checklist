use crate::{PeopleScope, PeopleWindow};
use checklist_domain::protocol::ReadKind;
use checklist_store_core::Error;
use checklist_store_workspace_queries::scoped_projects;
use checklist_wire_people::{AgentWork, ComputerWork, ReceivedWork};
use serde_json::Value;
use sqlx::PgConnection;

const AGENTS_ROSTER_WORK_SQL: &str = concat!(
    include_str!("agents_session_base.sql"),
    " WHERE r.project_id = ANY($1::text[]) AND ",
    include_str!("agents_live_filter.sql"),
    " )",
    include_str!("agents_work_cte.sql"),
    include_str!("agents_roster_work_tail.sql"),
);

const AGENTS_SESSIONS_WORK_SQL: &str = concat!(
    include_str!("agents_session_base.sql"),
    " WHERE r.project_id = ANY($1::text[]) AND ($3::text IS NULL OR (r.machine_id = $3 AND COALESCE(m_ib.id, 'unknown') = $3)) AND ($4::boolean OR (",
    include_str!("agents_live_filter.sql"),
    " )) )",
    include_str!("agents_work_cte.sql"),
    include_str!("agents_sessions_work_tail.sql"),
);

pub async fn page(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    window: &PeopleWindow,
) -> Result<Vec<Value>, Error> {
    let work_view = scope.query.get("view") == Some("work");
    match scope.kind {
        ReadKind::Roster | ReadKind::Agents if work_view => work_view_page(db, scope, window).await,
        ReadKind::Roster => legacy_roster(
            db,
            scope,
            window,
            include_str!("agents_roster.sql"),
            "include_quiet",
        )
        .await?
        .into_iter()
        .map(typed_row::<ComputerWork>)
        .collect(),
        ReadKind::Agents => legacy_roster(
            db,
            scope,
            window,
            include_str!("agents_sessions.sql"),
            "include_ended",
        )
        .await?
        .into_iter()
        .map(typed_row::<AgentWork>)
        .collect(),
        ReadKind::Received => received(db, scope, window).await,
        _ => Err(Error::InvalidInput),
    }
}

async fn work_project_slices(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
) -> Result<(Vec<String>, Vec<String>), Error> {
    if scope.ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let allowed: Vec<String> = scope.ids.iter().map(|id| (*id).to_owned()).collect();
    let effective = scoped_projects(
        db,
        &allowed,
        scope.project,
        scope.allow_archived(),
        scope.audience,
    )
    .await?;
    let tickets = effective
        .iter()
        .filter(|id| scope.can_read_tickets(id))
        .cloned()
        .collect();
    Ok((effective, tickets))
}

async fn work_view_page(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    window: &PeopleWindow,
) -> Result<Vec<Value>, Error> {
    let (projects, tickets) = work_project_slices(db, scope).await?;
    if projects.is_empty() {
        return Ok(Vec::new());
    }
    if scope.kind == ReadKind::Roster {
        let rows: Vec<Value> = sqlx::query_scalar(AGENTS_ROSTER_WORK_SQL)
            .bind(&projects)
            .bind(&tickets)
            .bind(scope.query.get("include_quiet") == Some("true"))
            .bind(window.fetch())
            .bind(window.offset)
            .fetch_all(db)
            .await?;
        return rows.into_iter().map(typed_row::<ComputerWork>).collect();
    }
    let rows: Vec<Value> = sqlx::query_scalar(AGENTS_SESSIONS_WORK_SQL)
        .bind(&projects)
        .bind(&tickets)
        .bind(scope.query.get("machine_id"))
        .bind(scope.query.get("include_ended") == Some("true"))
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(typed_row::<AgentWork>).collect()
}

async fn legacy_roster(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    window: &PeopleWindow,
    sql: &'static str,
    flag: &str,
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(sql)
        .bind(scope.ids)
        .bind(scope.query.get("machine_id"))
        .bind(scope.query.get(flag) == Some("true"))
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?)
}

pub async fn require_session(db: &mut PgConnection, scope: &PeopleScope<'_>) -> Result<(), Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.agents_roster_sessions WHERE project_id=$1 AND session_id=$2)",
    )
    .bind(scope.project()?)
    .bind(scope.session()?)
    .fetch_one(db)
    .await?;
    if exists { Ok(()) } else { Err(Error::NotFound) }
}

async fn received(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    window: &PeopleWindow,
) -> Result<Vec<Value>, Error> {
    let project = scope.project()?;
    let can_read_tickets = scope.can_read_tickets(project);
    let rows: Vec<Value> = sqlx::query_scalar(include_str!("agents_received.sql"))
        .bind(project)
        .bind(scope.session()?)
        .bind(window.fetch())
        .bind(window.offset)
        .bind(can_read_tickets)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(typed_row::<ReceivedWork>).collect()
}

pub async fn message(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    message_id: &str,
) -> Result<String, Error> {
    require_session(db, scope).await?;
    let cap = scope.kind.byte_limit(scope.query) as i32;
    let (body, bytes): (Option<String>, i32) = sqlx::query_as(
        "SELECT CASE WHEN octet_length(m.body)<=$4 THEN m.body END,octet_length(m.body)
         FROM checklist.messages m WHERE m.project_id=$1 AND m.id=$3 AND EXISTS (
           SELECT FROM checklist.agents_received_rows r
           WHERE (r.project_id,r.message_id)=(m.project_id,m.id) AND r.recipient=$2 AND r.visible)",
    )
    .bind(scope.project()?)
    .bind(scope.session()?)
    .bind(message_id)
    .bind(cap)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    body.ok_or(if bytes > cap {
        Error::ResultTooLarge
    } else {
        Error::Conflict
    })
}

fn typed_row<T: serde::de::DeserializeOwned + serde::Serialize>(
    row: Value,
) -> Result<Value, Error> {
    let parsed: T = serde_json::from_value(row).map_err(|_| Error::Conflict)?;
    serde_json::to_value(parsed).map_err(|_| Error::Conflict)
}
