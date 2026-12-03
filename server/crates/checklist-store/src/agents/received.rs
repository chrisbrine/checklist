use super::{
    Boundary, Page, PageRow, owner_snapshot, page, scope_revision, session_visible,
    validate_selector,
};
use crate::{
    Error,
    identity::{AuthError, IdentityService},
    projects::{ReadError, ResourceView},
};
use checklist_domain::communication::{explicitly_received, preview};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::types::Json;
use std::sync::Arc;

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
    identity: Arc<IdentityService>,
    access: &str,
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
    let limit = page::limit(query.limit)?;
    let incarnation = identity.store.identity();
    let (mut tx, coverage) = owner_snapshot(identity, access, project).await?;
    let projects = coverage.project_ids();
    session_visible(&mut tx, &projects, session).await?;
    let send_target = if let Some(project) = project {
        let generation =
            crate::communication::recipient_generation(&mut tx, project, session).await?;
        Some(generation.map_or(
            Value::Null,
            |generation| json!({"recipient_generation":generation.to_string()}),
        ))
    } else {
        None
    };
    let scope = json!([
        coverage.binding(incarnation),
        "agents_received",
        session,
        project,
        limit,
        send_target
    ]);
    let page = Page::new(cursor_key, &scope, limit, query.cursor.as_deref())?;
    let first = Boundary::default();
    let after = page.after().unwrap_or(&first);
    let digest = scope_revision(&mut tx, &projects, "received", session).await?;
    let selected: Json<Vec<ReceivedRow>> = sqlx::query_scalar(include_str!("received_page.sql"))
        .bind(&projects)
        .bind(session)
        .bind(&after.project)
        .bind(&after.task)
        .bind(after.time)
        .bind(&after.id)
        .bind(i64::from(limit) + 1)
        .fetch_one(&mut *tx)
        .await?;
    let rows = selected.0.into_iter().map(|row| {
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
    });
    let view = page.finish(&digest, rows, send_target)?;
    tx.commit().await?;
    Ok(view)
}

pub async fn received_body<P: Send>(
    identity: Arc<IdentityService>,
    access: &str,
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
    let (mut tx, _) = owner_snapshot(identity, access, Some(project)).await?;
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
