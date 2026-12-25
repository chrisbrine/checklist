use crate::{MediaReply, MediaScope, build_media_task, clip_chars, fence::PreparedRead};
use checklist_domain::protocol::dto::MediaRound;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(crate) struct RoundRow {
    id: String,
    project_id: String,
    revision: String,
    type_id: String,
    type_title: String,
    type_retired: bool,
    title: String,
    state: String,
    item_count: i64,
    waiting_count: i64,
    task_id: Option<String>,
    task_key: Option<String>,
    task_title: Option<String>,
    task_status_name: Option<String>,
    created_at: String,
    check_draft_items: Value,
}

impl RoundRow {
    pub(crate) fn state(&self) -> &str {
        &self.state
    }

    pub(crate) async fn resolve_waiting(
        &self,
        db: &mut PgConnection,
        scope: &MediaScope<'_>,
    ) -> Result<i64, Error> {
        if !matches!(self.state.as_str(), "draft" | "open") {
            return Ok(0);
        }
        let mut waiting = self.waiting_count;
        for item_id in self
            .check_draft_items
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            waiting +=
                i64::from((scope.draft_readiness)(db, scope.project, &self.id, item_id).await?);
        }
        Ok(waiting.min(self.item_count))
    }

    pub(crate) fn to_media_round(&self, waiting: i64) -> MediaRound {
        MediaRound {
            id: self.id.clone(),
            project_id: self.project_id.clone(),
            revision: self.revision.clone(),
            type_id: self.type_id.clone(),
            type_title: clip_chars(&self.type_title, 512),
            type_retired: self.type_retired,
            title: clip_chars(&self.title, 512),
            state: self.state.clone(),
            item_count: self.item_count.to_string(),
            waiting_count: waiting.to_string(),
            task: build_media_task(
                self.task_id.clone(),
                self.task_key.clone(),
                self.task_title.clone(),
                self.task_status_name.clone(),
            ),
            created_at: self.created_at.clone(),
        }
    }
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<MediaReply, Error> {
    let (offset, limit) = prep.page_window(scope)?;
    let states = state_filter(scope.query.get("state"));
    let rows: Vec<RoundRow> = sqlx::query_as(include_str!("sql/rounds_page.sql"))
        .bind(scope.project)
        .bind(states)
        .bind(scope.query.get("type_id"))
        .bind((limit + 1) as i64)
        .bind(offset as i64)
        .bind(scope.can_read_tickets)
        .fetch_all(&mut *db)
        .await?;
    let mut encoded = Vec::with_capacity(rows.len());
    for row in rows {
        let waiting = row.resolve_waiting(db, scope).await?;
        let dto = row.to_media_round(waiting);
        encoded.push(serde_json::to_value(dto).map_err(|_| Error::Conflict)?);
    }
    prep.finish_page(scope, (offset, limit), &encoded, &json!({}))
}

fn state_filter(raw: Option<&str>) -> &'static [&'static str] {
    match raw {
        None | Some("live") => &["draft", "open"],
        Some("earlier") => &["closed", "canceled", "archived"],
        Some("draft") => &["draft"],
        Some("open") => &["open"],
        Some("closed") => &["closed"],
        Some("canceled") => &["canceled"],
        Some("archived") => &["archived"],
        Some(_) => &[],
    }
}
