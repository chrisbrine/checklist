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
    include_str!("agents_work_page.sql"),
);

const AGENTS_SESSIONS_WORK_SQL: &str = concat!(
    include_str!("agents_session_base.sql"),
    " WHERE r.project_id = ANY($1::text[]) AND ($3::text IS NULL OR display.computer_id = $3) AND ($6::boolean OR (",
    include_str!("agents_live_filter.sql"),
    " )) )",
    include_str!("agents_work_cte.sql"),
    include_str!("agents_sessions_work_tail.sql"),
    include_str!("agents_work_page.sql"),
);

pub struct PeoplePage {
    pub rows: Vec<Value>,
    pub keys: Option<Vec<Vec<u8>>>,
}

pub async fn page(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    window: &PeopleWindow,
    cursor: Option<&[u8]>,
) -> Result<PeoplePage, Error> {
    if scope.query.get("view") == Some("work") {
        return work_view_page(db, scope, window, cursor).await;
    }
    if scope.kind == ReadKind::Received {
        return received(db, scope, window, cursor).await;
    }
    let rows = match scope.kind {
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
        _ => Err(Error::InvalidInput),
    }?;
    Ok(PeoplePage { rows, keys: None })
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

#[derive(sqlx::FromRow)]
struct WorkRows {
    basis: String,
    rows: sqlx::types::Json<Vec<Value>>,
}

async fn work_view_page(
    db: &mut PgConnection,
    scope: &PeopleScope<'_>,
    window: &PeopleWindow,
    cursor: Option<&[u8]>,
) -> Result<PeoplePage, Error> {
    let (projects, tickets) = work_project_slices(db, scope).await?;
    let (offset, prior) = work_position(cursor)?;
    let raw: WorkRows = match scope.kind {
        ReadKind::Roster => {
            sqlx::query_as(AGENTS_ROSTER_WORK_SQL)
                .bind(&projects)
                .bind(&tickets)
                .bind(scope.query.get("include_quiet") == Some("true"))
                .bind(window.fetch())
                .bind(offset)
                .fetch_one(db)
                .await?
        }
        ReadKind::Agents => {
            sqlx::query_as(AGENTS_SESSIONS_WORK_SQL)
                .bind(&projects)
                .bind(&tickets)
                .bind(scope.query.get("machine_id"))
                .bind(window.fetch())
                .bind(offset)
                .bind(scope.query.get("include_ended") == Some("true"))
                .fetch_one(db)
                .await?
        }
        _ => return Err(Error::InvalidInput),
    };
    if prior.is_some_and(|basis| basis != raw.basis) {
        return Err(Error::CursorReset);
    }
    let convert = if scope.kind == ReadKind::Roster {
        typed_row::<ComputerWork>
    } else {
        typed_row::<AgentWork>
    };
    let rows = raw
        .rows
        .0
        .into_iter()
        .map(convert)
        .collect::<Result<Vec<_>, _>>()?;
    let keys = (1..=rows.len())
        .map(|n| serde_json::to_vec(&(offset + n as i64, &raw.basis)).map_err(|_| Error::Conflict))
        .collect::<Result<_, _>>()?;
    Ok(PeoplePage {
        rows,
        keys: Some(keys),
    })
}

pub(crate) fn work_position(cursor: Option<&[u8]>) -> Result<(i64, Option<String>), Error> {
    let Some(bytes) = cursor else {
        return Ok((0, None));
    };
    let (offset, basis): (i64, String) =
        serde_json::from_slice(bytes).map_err(|_| Error::CursorReset)?;
    if offset <= 0 || basis.is_empty() {
        return Err(Error::CursorReset);
    }
    Ok((offset, Some(basis)))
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
    cursor: Option<&[u8]>,
) -> Result<PeoplePage, Error> {
    let project = scope.project()?;
    let can_read_tickets = scope.can_read_tickets(project);
    let (after_task, after_time, after_id) = match cursor {
        None => (String::new(), i64::MIN, String::new()),
        Some(bytes) => {
            let (task, time, id): (String, i64, String) =
                serde_json::from_slice(bytes).map_err(|_| Error::CursorReset)?;
            if id.is_empty() {
                return Err(Error::CursorReset);
            }
            (task, time, id)
        }
    };
    let raw: Vec<(String, i64, String, Value)> =
        sqlx::query_as(include_str!("agents_received.sql"))
            .bind(project)
            .bind(scope.session()?)
            .bind(window.fetch())
            .bind(&after_task)
            .bind(after_time)
            .bind(&after_id)
            .bind(can_read_tickets)
            .fetch_all(db)
            .await?;
    let mut rows = Vec::with_capacity(raw.len());
    let mut keys = Vec::with_capacity(raw.len());
    for (task, time, id, value) in raw {
        rows.push(typed_row::<ReceivedWork>(value)?);
        keys.push(serde_json::to_vec(&(task, time, id)).map_err(|_| Error::Conflict)?);
    }
    Ok(PeoplePage {
        rows,
        keys: Some(keys),
    })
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
