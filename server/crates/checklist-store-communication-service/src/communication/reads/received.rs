use super::*;
use std::sync::OnceLock;
mod page;

pub struct ReceivedQuery<'a> {
    pub session: &'a str,
    pub project: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub limit: Option<i64>,
}

pub struct ReceivedPage {
    pub view: ResourceView,
}

static BODY_LENGTH_SQL: OnceLock<String> = OnceLock::new();

/// The body length query with `RECEIVED_JOIN` expanded once.
fn body_length_sql() -> &'static str {
    BODY_LENGTH_SQL
        .get_or_init(|| format!("SELECT octet_length(m.body) {RECEIVED_JOIN} AND m.id=$3 LIMIT 1"))
}

const RECEIVED_JOIN: &str = " FROM checklist.deliveries d
   JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
   LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
   LEFT JOIN checklist.statuses st ON st.project_id=t.project_id AND st.id=t.status_id
   LEFT JOIN checklist.sessions sender ON sender.id=m.author_session_id
   WHERE d.recipient_session_id=$1 AND d.project_id::text=ANY($2)
     AND NOT COALESCE(t.purged,false) AND NOT COALESCE(t.trashed,false)";

async fn owner_coverage(
    db: &mut PgConnection,
    owner: &Subject,
    session: &str,
    project: Option<&str>,
) -> Result<Vec<(String, i64)>, ReadError> {
    if owner.audience != Audience::Owner {
        return Err(Error::Unauthorized.into());
    }
    let issuer: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.issuer_bindings i,checklist.installation v
          WHERE i.id=$1 AND i.kind='owner_device' AND i.generation=$2 AND i.revoked_at IS NULL
            AND v.authority_epoch=$3)",
    )
    .bind(owner.id.as_str())
    .bind(owner.generation)
    .bind(owner.epoch)
    .fetch_one(&mut *db)
    .await?;
    if !issuer {
        return Err(Error::Unauthorized.into());
    }
    let grants: Vec<(String, i64)> = sqlx::query_as(
        "SELECT g.project_id::text,g.generation::bigint FROM checklist.project_grants g
         WHERE g.issuer_id=$1 AND g.revoked_at IS NULL AND ($2::text IS NULL OR g.project_id=$2)
         AND (EXISTS (SELECT 1 FROM checklist.session_projects p
               WHERE p.project_id=g.project_id AND p.session_id=$3)
              OR EXISTS (SELECT 1 FROM checklist.deliveries d
               WHERE d.project_id=g.project_id AND d.recipient_session_id=$3))
         ORDER BY g.project_id COLLATE \"C\"",
    )
    .bind(owner.id.as_str())
    .bind(project)
    .bind(session)
    .fetch_all(db)
    .await?;
    if grants.is_empty() {
        return Err(Error::NotFound.into());
    }
    Ok(grants)
}

/// Page only actual recipient evidence. The transport supplies its private
/// cursor key and performs owner token admission in the same snapshot.
pub async fn received(
    db: &mut PgConnection,
    owner: &Subject,
    query: ReceivedQuery<'_>,
    cursor_key: &[u8],
) -> Result<ReceivedPage, ReadError> {
    let grants = owner_coverage(db, owner, query.session, query.project).await?;
    let projects: Vec<_> = grants.iter().map(|p| p.0.as_str()).collect();
    let (incarnation, now): (Uuid,i64) = sqlx::query_as(
        "SELECT incarnation,EXTRACT(EPOCH FROM statement_timestamp())::bigint FROM checklist.installation",
    ).fetch_one(&mut *db).await?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(Error::InvalidInput.into());
    }
    let event: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq),0) FROM checklist.events
         WHERE project_id::text=ANY($1) AND (entity_kind IN ('message','delivery','session','task','status','attempt')
                 OR kind='message_delivery_updated')",
    ).bind(&projects).fetch_one(&mut *db).await?;
    let send_target = if let Some(project) = query.project {
        routing::recipient(db, project, query.session)
            .await?
            .map(|s| json!({"recipient_generation":s.generation.to_string()}))
    } else {
        None
    };
    let binding = received_binding(
        owner,
        &query,
        &grants,
        (incarnation, limit, event),
        &send_target,
    );
    let cursor_binding = Digest::canonical(&("agents_received", &binding))
        .map_err(Error::from)?
        .to_string();
    let after = query
        .cursor
        .map(|c| checklist_store_cursors::open_page(c, &cursor_binding, now, cursor_key))
        .transpose()
        .map_err(|_| ReadError::Rule("CURSOR_RESET", json!({})))?
        .unwrap_or(0);

    let mut rows = page::load(db, &query, &projects, limit, after).await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = received_next(&rows, more, &cursor_binding, now, cursor_key)?;
    let records: Vec<_> = rows.into_iter().map(page::record).collect();
    let data =
        json!({"items":records,"has_more":more,"next_cursor":next,"send_target":send_target});
    let etag = checklist_store_projects::resource_etag(
        &binding,
        "agents_received",
        query.project,
        &json!({"boundary":after}),
        &data,
        Some(&cursor_binding),
    )?;
    Ok(ReceivedPage {
        view: ResourceView { data, etag },
    })
}

pub async fn received_body<P>(
    db: &mut PgConnection,
    owner: &Subject,
    session: &str,
    project: &str,
    message: &str,
    reserve: impl FnOnce(usize) -> Option<P>,
) -> Result<(String, P), ReadError> {
    const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
    let grants = owner_coverage(db, owner, session, Some(project)).await?;
    let projects: Vec<_> = grants.iter().map(|p| p.0.as_str()).collect();
    let length: i32 = sqlx::query_scalar(body_length_sql())
        .bind(session)
        .bind(&projects)
        .bind(message)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let length = usize::try_from(length).map_err(|_| Error::Conflict)?;
    if length > MAX_BODY_BYTES {
        return Err(ReadError::Rule(
            "FILE_TOO_LARGE",
            json!({"limit_bytes":MAX_BODY_BYTES}),
        ));
    }
    let permit = reserve(length).ok_or_else(|| ReadError::Rule("PROJECTION_BUSY", json!({})))?;
    let body =
        sqlx::query_scalar("SELECT body FROM checklist.messages WHERE project_id=$1 AND id=$2")
            .bind(project)
            .bind(message)
            .fetch_one(db)
            .await?;
    Ok((body, permit))
}

fn received_binding(
    owner: &Subject,
    query: &ReceivedQuery<'_>,
    grants: &[(String, i64)],
    versions: (Uuid, i64, i64),
    send_target: &Option<Value>,
) -> Value {
    let (incarnation, limit, event) = versions;
    json!([
        incarnation,
        owner.epoch,
        owner.id.as_str(),
        owner.generation,
        grants,
        query.session,
        query.project,
        limit,
        event,
        send_target
    ])
}

fn received_next(
    rows: &[(i64, Value, String, i32)],
    more: bool,
    cursor_binding: &str,
    now: i64,
    cursor_key: &[u8],
) -> Result<Option<String>, Error> {
    rows.last()
        .filter(|_| more)
        .map(|(position, _, _, _)| {
            checklist_store_cursors::seal_page(*position, cursor_binding, now, cursor_key)
        })
        .transpose()
}

#[cfg(test)]
#[test]
fn body_length_sql_is_built_once_with_the_join_expanded() {
    let sql = body_length_sql();
    assert!(std::ptr::eq(sql, body_length_sql()));
    // The expanded join selects the sender and keeps the recipient filter.
    assert!(
        sql.contains("JOIN checklist.sessions sender") && sql.contains("d.recipient_session_id=$1")
    );
    assert!(!sql.contains("{RECEIVED_JOIN}"));
}
