use super::{pages::Window, *};

pub(super) async fn page(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Vec<Value>, Error> {
    match scope.kind {
        ReadKind::Roster => {
            let rows = roster(db, scope, window, ROSTER, "include_quiet").await?;
            rows.into_iter().map(|row| typed!(Computer, row)).collect()
        }
        ReadKind::Agents => {
            let rows = roster(db, scope, window, SESSIONS, "include_ended").await?;
            rows.into_iter().map(|row| typed!(Agent, row)).collect()
        }
        ReadKind::Received => received(db, scope, window).await,
        _ => Err(Error::InvalidInput),
    }
}

async fn roster(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
    sql: &'static str,
    flag: &str,
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(sql)
        .bind(&scope.ids)
        .bind(scope.query.get("machine_id"))
        .bind(scope.query.get(flag) == Some("true"))
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?)
}

const ROSTER: &str =
    "SELECT jsonb_build_object('id',c.machine_id,'project_id',c.project_id,
       'label',c.label,'session_count',count(*)::text)
     FROM checklist.agents_roster_computers c JOIN checklist.agents_roster_sessions s
       ON (s.project_id,s.machine_id)=(c.project_id,c.machine_id)
     WHERE c.project_id=ANY($1::text[]) AND ($2::text IS NULL OR c.machine_id=$2) AND ($3 OR s.is_current)
     GROUP BY c.project_id,c.machine_id,c.label
     ORDER BY c.project_id,c.label,c.machine_id LIMIT $4 OFFSET $5";

const SESSIONS: &str =
    "SELECT jsonb_build_object('id',s.session_id,'project_id',s.project_id,
       'machine_id',s.item->>'machine_id','label',s.item->>'label','provider',s.item->>'provider',
       'lifecycle',s.item->>'state','observation',s.item->>'observation_state',
       'role',COALESCE(worker.details->>'role','worker'))
     FROM checklist.agents_roster_sessions s JOIN checklist.sessions worker ON worker.id=s.session_id
     WHERE s.project_id=ANY($1::text[]) AND ($2::text IS NULL OR s.machine_id=$2) AND ($3 OR s.is_current)
     ORDER BY s.project_id,s.machine_id,s.session_id LIMIT $4 OFFSET $5";

pub(super) async fn require_session(db: &mut PgConnection, scope: &Scope<'_>) -> Result<(), Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.agents_roster_sessions
        WHERE project_id=$1 AND session_id=$2)",
    )
    .bind(scope.project()?)
    .bind(scope.object()?)
    .fetch_one(db)
    .await?;
    if exists { Ok(()) } else { Err(Error::NotFound) }
}

async fn received(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',r.sort_id,'project_id',r.project_id,'session_id',r.recipient,
          'task_id',m.task_id,'message_id',r.message_id,'sender',CASE m.author_kind
            WHEN 'owner' THEN 'You' WHEN 'system' THEN 'Checklist'
            ELSE COALESCE(sender.details->>'label',m.details->>'author_display','Agent') END,
          'origin',CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END,
          'kind',m.kind,'created_at',m.created_at,'delivery_state',r.receipt->>'state',
          'acknowledged_at',r.receipt->>'acknowledged_at',
          'purpose',m.details->>'purpose','action_requested',m.details->>'action_requested',
          'expected_response_state',m.details->'expected_response'->>'state',
          'text_preview',left(m.body,2048),'truncated',length(m.body)>2048)
         FROM checklist.agents_received_rows r JOIN checklist.messages m ON (m.project_id,m.id)=(r.project_id,r.message_id)
         LEFT JOIN checklist.sessions sender ON sender.id=m.author_session_id
         WHERE r.project_id=$1 AND r.recipient=$2 AND r.visible
         ORDER BY r.sort_task,r.sort_time,r.sort_id LIMIT $3 OFFSET $4")
        .bind(scope.project()?).bind(scope.object()?).bind(window.fetch()).bind(window.offset)
        .fetch_all(db).await?;
    rows.into_iter().map(|row| typed!(Received, row)).collect()
}

pub(super) async fn message(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    message: &str,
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
    .bind(scope.object()?)
    .bind(message)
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
