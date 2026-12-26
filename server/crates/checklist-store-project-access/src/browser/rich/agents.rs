use super::{pages::Window, *};

pub(super) async fn page(db: &mut PgConnection, scope: &Scope<'_>, window: &Window) -> Result<Vec<Value>, Error> {
    match scope.kind {
        ReadKind::Roster => roster(db, scope, window, include_str!("agents_roster.sql"), "include_quiet").await?
            .into_iter().map(|row| typed!(Computer, row)).collect(),
        ReadKind::Agents => roster(db, scope, window, include_str!("agents_sessions.sql"), "include_ended").await?
            .into_iter().map(|row| typed!(Agent, row)).collect(),
        ReadKind::Received => received(db, scope, window).await,
        _ => Err(Error::InvalidInput),
    }
}

async fn roster(db: &mut PgConnection, scope: &Scope<'_>, window: &Window, sql: &'static str, flag: &str) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(sql)
        .bind(&scope.ids).bind(scope.query.get("machine_id")).bind(scope.query.get(flag) == Some("true"))
        .bind(window.fetch()).bind(window.offset).fetch_all(db).await?)
}

pub(super) async fn require_session(db: &mut PgConnection, scope: &Scope<'_>) -> Result<(), Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.agents_roster_sessions WHERE project_id=$1 AND session_id=$2)",
    ).bind(scope.project()?).bind(scope.object()?).fetch_one(db).await?;
    if exists { Ok(()) } else { Err(Error::NotFound) }
}

async fn received(db: &mut PgConnection, scope: &Scope<'_>, window: &Window) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(include_str!("agents_received.sql"))
        .bind(scope.project()?).bind(scope.object()?).bind(window.fetch()).bind(window.offset)
        .fetch_all(db).await?;
    rows.into_iter().map(|row| typed!(Received, row)).collect()
}

pub(super) async fn message(db: &mut PgConnection, scope: &Scope<'_>, message: &str) -> Result<String, Error> {
    require_session(db, scope).await?;
    let cap = scope.kind.byte_limit(scope.query) as i32;
    let (body, bytes): (Option<String>, i32) = sqlx::query_as(
        "SELECT CASE WHEN octet_length(m.body)<=$4 THEN m.body END,octet_length(m.body)
         FROM checklist.messages m WHERE m.project_id=$1 AND m.id=$3 AND EXISTS (
           SELECT FROM checklist.agents_received_rows r
           WHERE (r.project_id,r.message_id)=(m.project_id,m.id) AND r.recipient=$2 AND r.visible)",
    ).bind(scope.project()?).bind(scope.object()?).bind(message).bind(cap).fetch_optional(db).await?.ok_or(Error::NotFound)?;
    body.ok_or(if bytes > cap { Error::ResultTooLarge } else { Error::Conflict })
}
