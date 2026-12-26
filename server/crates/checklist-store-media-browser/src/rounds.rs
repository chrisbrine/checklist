use crate::{
    MediaReply, MediaScope, build_media_task, clip_chars, draft_readiness, fence::PreparedRead,
};
use checklist_domain::protocol::dto::MediaRound;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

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

    pub(crate) fn visible_task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }

    pub(crate) fn draft_items_to_check(&self) -> Vec<(String, String)> {
        if self.state != "draft" {
            return Vec::new();
        }
        self.check_draft_items
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|item_id| (self.id.clone(), item_id.to_owned()))
            .collect()
    }

    pub(crate) fn resolve_waiting_from(&self, ready: &HashMap<(String, String), bool>) -> i64 {
        if !matches!(self.state.as_str(), "draft" | "open") {
            return 0;
        }
        let extra = self
            .draft_items_to_check()
            .into_iter()
            .filter(|pair| ready.get(pair) == Some(&true))
            .count() as i64;
        (self.waiting_count + extra).min(self.item_count)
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
    let pairs: Vec<(String, String)> = rows.iter().flat_map(RoundRow::draft_items_to_check).collect();
    let ready = draft_readiness::evaluate_batch(db, scope.project, &pairs).await?;
    let mut encoded = Vec::with_capacity(rows.len());
    for row in rows {
        let waiting = row.resolve_waiting_from(&ready);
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
