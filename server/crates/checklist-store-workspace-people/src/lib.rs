//! Scoped Agents roster, sessions, Received and Activity read projections (CL-865 F / 1A).

#[cfg(test)]
mod tests;

use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_core::Error;
use checklist_store_workspace_queries::{SelectionAudience, validate_activity_filter};
use checklist_wire_people::{AgentWork, ComputerWork, ReceivedWork};
use serde_json::Value;
use sqlx::PgConnection;

/// Narrow validated read window passed by `checklist-store-project-access`.
pub struct PeopleWindow {
    pub offset: i64,
    pub limit: usize,
}

impl PeopleWindow {
    fn fetch(&self) -> i64 {
        self.limit as i64 + 1
    }
}

/// Transaction-scoped inputs supplied after authority checks in `checklist-store-project-access`.
pub struct PeopleScope<'a> {
    pub kind: ReadKind,
    pub audience: SelectionAudience,
    pub project: Option<&'a str>,
    pub session: Option<&'a str>,
    pub ids: &'a [&'a str],
    pub query: &'a ReadQuery,
}

impl PeopleScope<'_> {
    fn project(&self) -> Result<&str, Error> {
        self.project.ok_or(Error::InvalidInput)
    }

    fn session(&self) -> Result<&str, Error> {
        self.session.ok_or(Error::InvalidInput)
    }
}

pub fn is_people_kind(kind: ReadKind) -> bool {
    matches!(
        kind,
        ReadKind::Roster | ReadKind::Agents | ReadKind::Received | ReadKind::WorkspaceActivity
    )
}

pub async fn page(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    window: &PeopleWindow,
) -> Result<Vec<Value>, Error> {
    if matches!(scope.kind, ReadKind::Roster | ReadKind::Agents)
        && scope.query.get("view") == Some("work")
    {
        // Enabled by CL-905 (1A); explicitly rejected until implemented.
        return Err(Error::InvalidInput);
    }
    match scope.kind {
        ReadKind::Roster => roster(db, scope, window, include_str!("agents_roster.sql"), "include_quiet")
            .await?
            .into_iter()
            .map(typed_row::<ComputerWork>)
            .collect(),
        ReadKind::Agents => roster(db, scope, window, include_str!("agents_sessions.sql"), "include_ended")
            .await?
            .into_iter()
            .map(typed_row::<AgentWork>)
            .collect(),
        ReadKind::Received => received(db, scope, window).await,
        ReadKind::WorkspaceActivity => activity_page(scope, window),
        _ => Err(Error::InvalidInput),
    }
}

fn activity_page(scope: &PeopleScope<'_>, window: &PeopleWindow) -> Result<Vec<Value>, Error> {
    let _ = scope.audience;
    let _ = validate_activity_filter(scope.project, scope.query.get("text"), Some(window.limit))?;
    // Enabled by CL-905 (1A); explicitly rejected until implemented.
    Err(Error::InvalidInput)
}

async fn roster(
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
    let rows = sqlx::query_scalar(include_str!("agents_received.sql"))
        .bind(scope.project()?)
        .bind(scope.session()?)
        .bind(window.fetch())
        .bind(window.offset)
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

fn typed_row<T: serde::de::DeserializeOwned + serde::Serialize>(row: Value) -> Result<Value, Error> {
    let parsed: T = serde_json::from_value(row).map_err(|_| Error::Conflict)?;
    serde_json::to_value(parsed).map_err(|_| Error::Conflict)
}
