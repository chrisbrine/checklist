use super::Input;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) fn uses_counter_scoped(input: &Input) -> bool {
    input.epic_id.is_none() && input.triage_id.is_none() && input.keys.is_none()
}

pub(super) fn uses_fast_worker(input: &Input) -> bool {
    !input.owner_view()
        && uses_counter_scoped(input)
        && input.query().is_empty()
        && input.status_ids.is_empty()
}

pub(super) fn uses_fast_board(input: &Input) -> bool {
    let Some(view) = input.view.as_ref() else {
        return false;
    };
    uses_counter_scoped(input)
        && input.query().is_empty()
        && matches!(view.surface.as_str(), "tickets" | "archived")
        && is_default_board_view(view)
}

fn is_default_board_view(view: &crate::browser_protocol::View) -> bool {
    view.status_filter == "all"
        && view.tag_filter == "all"
        && view.group_by == "status"
        && view.order_by == "manual"
        && view.tag_ids.as_deref().unwrap_or(&[]).is_empty()
        && [
            view.planned_assignee.as_deref(),
            view.actual_assignee.as_deref(),
            view.epic_id.as_deref(),
            view.triage_id.as_deref(),
        ]
        .into_iter()
        .all(is_all)
}

fn is_all(value: Option<&str>) -> bool {
    matches!(value, None | Some("all"))
}

pub(super) fn buckets_for(
    owner_view: bool,
    surface: &str,
    archived: bool,
) -> &'static [&'static str] {
    if !owner_view {
        return if archived {
            &["archived"]
        } else {
            &["open", "closed"]
        };
    }
    match surface {
        "archived" => &["closed", "archived"],
        "trash" => &["trash"],
        _ => &["open"],
    }
}

/// O(1) scoped ticket total from `checklist.ticket_category_counters`.
pub(super) async fn scoped_count(
    db: &mut PgConnection,
    ids: &[&str],
    owner_view: bool,
    surface: &str,
    archived: bool,
) -> Result<i64, Error> {
    if ids.is_empty() {
        return Ok(0);
    }
    let buckets = buckets_for(owner_view, surface, archived);
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(sum(ticket_count), 0)::bigint
         FROM checklist.ticket_category_counters
         WHERE project_id = ANY($1::text[]) AND bucket = ANY($2::text[])",
    )
    .bind(ids)
    .bind(buckets)
    .fetch_one(db)
    .await?)
}

/// O(1) total and per-category breakdown from `checklist.ticket_category_counters`.
pub(super) async fn category_counts(
    db: &mut PgConnection,
    ids: &[&str],
    surface: &str,
) -> Result<(i64, Value), Error> {
    if ids.is_empty() {
        return Ok((0, json!([])));
    }
    let buckets = buckets_for(true, surface, false);
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT status_category, sum(ticket_count)::bigint
         FROM checklist.ticket_category_counters
         WHERE project_id = ANY($1::text[]) AND bucket = ANY($2::text[])
         GROUP BY status_category
         HAVING sum(ticket_count) > 0
         ORDER BY status_category",
    )
    .bind(ids)
    .bind(buckets)
    .fetch_all(db)
    .await?;
    let total: i64 = rows.iter().map(|(_, count)| *count).sum();
    let categories: Vec<Value> = rows
        .into_iter()
        .map(|(category, count)| json!({"category": category, "count": count.to_string()}))
        .collect();
    Ok((total, json!(categories)))
}
