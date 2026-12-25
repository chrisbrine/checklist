use crate::{MediaReply, MediaScope, fence::PreparedRead};
use checklist_domain::protocol::{
    MediaView,
    dto::{MediaCounts, MediaCountsDetail, MediaItemShown},
};
use checklist_store_core::Error;
use serde_json::json;
use sqlx::PgConnection;
use std::collections::BTreeSet;

#[derive(sqlx::FromRow)]
struct CountsRow {
    schema_valid: bool,
    same_as_found: bool,
    item_found: bool,
    item_shown: bool,
    total: i64,
    shown_count: i64,
    pending: i64,
    accepted: i64,
    changes_requested: i64,
    needs_look: i64,
    stale: i64,
    excluded: i64,
}

pub(crate) struct FilterArgs {
    check_fields: Vec<String>,
    choice_sorts: Vec<String>,
    same_item: Option<String>,
    same_fields: Vec<String>,
    suggestions: Option<String>,
    has_note: bool,
    note_items: Vec<String>,
    dispositions: Vec<String>,
    pub(crate) g0: Option<String>,
    pub(crate) g1: Option<String>,
    pub(crate) sorts: [(Option<String>, Option<String>, String); 3],
}

impl FilterArgs {
    pub(crate) fn from_view(view: &MediaView) -> Self {
        let mut check = BTreeSet::new();
        let mut choice = BTreeSet::new();
        if let Some(same) = &view.same_as {
            check.extend(same.field_ids.iter().cloned());
        }
        check.extend(view.columns.iter().chain(&view.group_by).cloned());
        let mut sorts = [
            (None, None, "ascending".to_owned()),
            (None, None, "ascending".to_owned()),
            (None, None, "ascending".to_owned()),
        ];
        for (idx, entry) in view.sort.iter().take(3).enumerate() {
            sorts[idx] = collect_sort_entry(entry, &mut check, &mut choice);
        }
        Self {
            check_fields: check.into_iter().collect(),
            choice_sorts: choice.into_iter().collect(),
            same_item: view.same_as.as_ref().map(|s| s.item_id.clone()),
            same_fields: view
                .same_as
                .as_ref()
                .map_or_else(Vec::new, |s| s.field_ids.clone()),
            suggestions: view.suggestions.clone(),
            has_note: view.has_note == Some(true),
            note_items: view.note_item_ids.clone(),
            dispositions: view.dispositions.clone(),
            g0: view.group_by.first().cloned(),
            g1: view.group_by.get(1).cloned(),
            sorts,
        }
    }

    pub(crate) fn bind_base<'a, O>(
        &'a self,
        query: sqlx::query::QueryAs<'a, sqlx::Postgres, O, sqlx::postgres::PgArguments>,
        project: &'a str,
        round_id: &'a str,
    ) -> sqlx::query::QueryAs<'a, sqlx::Postgres, O, sqlx::postgres::PgArguments> {
        query
            .bind(project)
            .bind(round_id)
            .bind(&self.check_fields)
            .bind(&self.choice_sorts)
            .bind(&self.same_item)
            .bind(&self.same_fields)
            .bind(&self.suggestions)
            .bind(self.has_note)
            .bind(&self.note_items)
            .bind(&self.dispositions)
    }
}

fn collect_sort_entry(
    entry: &checklist_domain::protocol::MediaSort,
    check: &mut BTreeSet<String>,
    choice: &mut BTreeSet<String>,
) -> (Option<String>, Option<String>, String) {
    let order = entry.order.as_deref().unwrap_or("ascending").to_owned();
    if let Some(fid) = &entry.field_id {
        check.insert(fid.clone());
        if order == "declared_choice_order" {
            choice.insert(fid.clone());
        }
    }
    (entry.field_id.clone(), entry.key.clone(), order)
}

pub(crate) async fn read_counts(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    prep: &PreparedRead<'_>,
) -> Result<MediaReply, Error> {
    let view = scope.query.media_filter().unwrap_or_default();
    let args = FilterArgs::from_view(&view);
    let item_id = scope.query.get("item_id");
    let row = fetch_counts(db, scope.project, round_id, &args, item_id).await?;
    if !row.schema_valid {
        return Err(Error::InvalidInput);
    }
    if !row.same_as_found || !row.item_found {
        return Err(Error::NotFound);
    }
    let detail = counts_detail(scope.project, round_id, item_id, row);
    MediaReply::json(
        scope,
        json!({"schema_version": 1, "item": detail}),
        Some(prep.plain.clone()),
    )
}

async fn fetch_counts(
    db: &mut PgConnection,
    project: &str,
    round_id: &str,
    args: &FilterArgs,
    item_id: Option<&str>,
) -> Result<CountsRow, Error> {
    args.bind_base(
        sqlx::query_as(concat!(
            include_str!("sql/items_base.sql"),
            include_str!("sql/items_counts.sql"),
        )),
        project,
        round_id,
    )
    .bind(item_id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)
}

fn counts_detail(
    project: &str,
    round_id: &str,
    item_id: Option<&str>,
    row: CountsRow,
) -> MediaCountsDetail {
    MediaCountsDetail {
        project_id: project.to_owned(),
        round_id: round_id.to_owned(),
        counts: MediaCounts {
            total: row.total.to_string(),
            shown: row.shown_count.to_string(),
            pending: row.pending.to_string(),
            accepted: row.accepted.to_string(),
            changes_requested: row.changes_requested.to_string(),
            needs_look: row.needs_look.to_string(),
            stale: row.stale.to_string(),
            excluded: row.excluded.to_string(),
        },
        item: item_id.map(|id| MediaItemShown {
            id: id.to_owned(),
            shown: row.item_shown,
        }),
    }
}
