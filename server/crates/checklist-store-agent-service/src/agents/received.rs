use super::{
    Boundary, OwnerSnapshot, Page, PageRow, ScopedSnapshot, page, scope_revision, session_visible,
    validate_selector,
};
use checklist_domain::communication::{explicitly_received, preview};
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::{ReadError, ResourceView};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Json};

const FULL_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceivedQuery {
    pub project_id: Option<String>,
    pub limit: Option<u8>,
    pub cursor: Option<String>,
    pub message_id: Option<String>,
}

#[derive(Deserialize)]
struct ReceivedRow(String, String, i64, String, Value, String, usize);

pub async fn received(
    auth: &impl OwnerSnapshot,
    session: &str,
    query: &ReceivedQuery,
    cursor_key: &[u8; 32],
) -> Result<ResourceView, AuthError> {
    let project = query.project_id.as_deref();
    validate_selector(project)?;
    validate_selector(Some(session))?;
    if query.message_id.is_some() {
        return Err(Error::InvalidInput.into());
    }
    let ScopedSnapshot {
        mut tx,
        projects,
        binding,
    } = auth.snapshot(project).await?;
    let projects: Vec<&str> = projects.iter().map(String::as_str).collect();
    session_visible(&mut tx, &projects, session).await?;
    let view = received_page(&mut tx, &projects, &binding, session, query, cursor_key).await?;
    tx.commit().await?;
    Ok(view)
}

pub(super) async fn received_page(
    db: &mut PgConnection,
    projects: &[&str],
    binding: &Value,
    session: &str,
    query: &ReceivedQuery,
    cursor_key: &[u8; 32],
) -> Result<ResourceView, AuthError> {
    let project = query.project_id.as_deref();
    let limit = page::limit(query.limit)?;
    let send_target = if let Some(project) = project {
        let generation =
            checklist_store_communication_service::communication::recipient_generation(
                db, project, session,
            )
            .await?;
        Some(generation.map_or(
            Value::Null,
            |generation| json!({"recipient_generation":generation.to_string()}),
        ))
    } else {
        None
    };
    let scope = json!([
        binding,
        "agents_received",
        session,
        project,
        limit,
        send_target
    ]);
    let page = Page::new(cursor_key, &scope, limit, query.cursor.as_deref())?;
    let first = Boundary::default();
    let after = page.after().unwrap_or(&first);
    let digest = scope_revision(db, projects, "received", session).await?;
    let selected: Json<Vec<ReceivedRow>> = sqlx::query_scalar(include_str!("received_page.sql"))
        .bind(projects)
        .bind(session)
        .bind(&after.project)
        .bind(&after.task)
        .bind(after.time)
        .bind(&after.id)
        .bind(i64::from(limit) + 1)
        .fetch_one(db)
        .await?;
    let rows = selected.0.into_iter().map(page_row);
    Ok(page.finish(&digest, rows, send_target)?)
}

pub async fn received_body<P: Send>(
    auth: &impl OwnerSnapshot,
    session: &str,
    query: &ReceivedQuery,
    reserve: impl FnOnce(usize) -> Option<P> + Send,
) -> Result<(String, P), ReadError> {
    let (project, message) = query
        .project_id
        .as_deref()
        .zip(query.message_id.as_deref())
        .ok_or(Error::InvalidInput)?;
    validate_selector(Some(project))?;
    validate_selector(Some(message))?;
    validate_selector(Some(session))?;
    if query.limit.is_some() || query.cursor.is_some() {
        return Err(Error::InvalidInput.into());
    }
    let ScopedSnapshot { mut tx, .. } = auth.snapshot(Some(project)).await?;
    let size: i32 = sqlx::query_scalar(include_str!("evidence.sql"))
        .bind(project)
        .bind(session)
        .bind(message)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    let size = usize::try_from(size).map_err(|_| Error::Conflict)?;
    if size > FULL_MESSAGE_BYTES {
        return Err(ReadError::Rule(
            "FILE_TOO_LARGE",
            json!({"limit_bytes":FULL_MESSAGE_BYTES}),
        ));
    }
    // Fetch the body only after a transport-wide reservation. The exact
    // evidence and length remain fixed in the same authorized snapshot.
    let permit = reserve(size).ok_or_else(|| ReadError::Rule("PROJECTION_BUSY", json!({})))?;
    let body: String =
        sqlx::query_scalar("SELECT body FROM checklist.messages WHERE project_id=$1 AND id=$2")
            .bind(project)
            .bind(message)
            .fetch_one(&mut *tx)
            .await?;
    if body.len() != size {
        return Err(Error::Conflict.into());
    }
    tx.commit().await?;
    Ok((body, permit))
}

fn page_row(row: ReceivedRow) -> PageRow {
    let ReceivedRow(project, task, time, id, mut item, body, source_bytes) = row;
    let (prefix, cut) = preview(&body, 8192);
    let receipt = &item["receipt"];
    item["received"] = json!(explicitly_received(
        receipt["state"].as_str().unwrap_or_default(),
        receipt["acknowledged_at"].is_string(),
    ));
    item["text_preview"] = json!(prefix);
    item["truncated"] = json!(cut || source_bytes > prefix.len());
    PageRow {
        boundary: Boundary {
            project,
            task,
            time,
            id,
        },
        item,
    }
}
