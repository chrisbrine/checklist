use crate::decode::Scope;
use crate::dto::{
    ActiveAttemptRow, GroupPage, OverviewEnvelope, OverviewRequestRow, OverviewSummaryEnvelope,
    OverviewSummaryPage, OverviewTicketRow, ProjectCountRow, RecentReviewRow,
};

use checklist_wire_reads::protocol::{
    MAX_ROWS, cursor_valid, decimal_u64, dto::TicketSummary, id_valid, pagination_valid,
    revision_valid, unique_items,
};

const MAX_REQUEST_PREVIEWS: usize = 3;

pub(crate) fn overview_valid(env: &OverviewEnvelope, scope: &Scope) -> bool {
    let g = &env.groups;
    env.schema_version == 1
        && env.workspace_version == 1
        && env.surface == "overview"
        && opt_preview(
            &g.project_counts,
            "project_counts",
            20,
            |r| (&r.project_id, &r.id),
            |r| project_count_valid(r, scope),
        )
        && opt_ticket_preview(&g.needs_pickup, "needs_pickup", 5, scope)
        && opt_ticket_preview(&g.needs_review, "needs_review", 5, scope)
        && opt_ticket_preview(&g.needs_active, "needs_active", 5, scope)
        && opt_ticket_preview(&g.needs_quiet, "needs_quiet", 5, scope)
        && opt_ticket_preview(&g.needs_recovery, "needs_recovery", 5, scope)
        && opt_preview(
            &g.recent_reviews,
            "recent_reviews",
            12,
            |r| (&r.project_id, &r.id),
            |r| review_row_valid(r, scope),
        )
        && opt_ticket_preview(&g.completed_since, "completed_since", 20, scope)
}

fn opt_ticket_preview(
    page: &Option<GroupPage<OverviewTicketRow>>,
    surface: &str,
    cap: usize,
    scope: &Scope,
) -> bool {
    opt_preview(
        page,
        surface,
        cap,
        |r| (&r.project_id, &r.id),
        |r| ticket_row_valid(r, scope),
    )
}

fn opt_preview<T>(
    page: &Option<GroupPage<T>>,
    surface: &str,
    cap: usize,
    key: impl Fn(&T) -> (&str, &str),
    valid: impl Fn(&T) -> bool,
) -> bool {
    let Some(page) = page else { return true };
    if page.available == Some(false) {
        return page.schema_version.is_none()
            && page.workspace_version.is_none()
            && page.surface.is_none()
            && page.rows.as_deref().is_none_or(<[T]>::is_empty)
            && page.total.is_none()
            && page.has_more.is_none_or(|has| !has)
            && page.next_cursor.is_none()
            && page.previous_cursor.is_none();
    }
    page.previous_cursor.is_none() && group_rows_valid(page, surface, cap, key, valid)
}

pub(crate) fn focused_group_valid<T>(
    page: &GroupPage<T>,
    surface: &str,
    key: impl Fn(&T) -> (&str, &str),
    valid: impl Fn(&T) -> bool,
) -> bool {
    page.schema_version == Some(1)
        && page.workspace_version == Some(1)
        && page.surface.as_deref() == Some(surface)
        && page.available != Some(false)
        && group_rows_valid(page, surface, MAX_ROWS, key, valid)
}

fn group_rows_valid<T>(
    page: &GroupPage<T>,
    surface: &str,
    cap: usize,
    key: impl Fn(&T) -> (&str, &str),
    valid: impl Fn(&T) -> bool,
) -> bool {
    let Some(total) = page.total.as_deref().and_then(decimal_u64) else {
        return false;
    };
    let (Some(rows), Some(has_more)) = (page.rows.as_deref(), page.has_more) else {
        return false;
    };
    page.surface.as_deref().is_none_or(|s| s == surface)
        && rows.len() <= cap
        && window_valid(
            total,
            rows.len(),
            has_more,
            &page.next_cursor,
            &page.previous_cursor,
        )
        && unique_items(rows.iter().map(key), cap)
        && rows.iter().all(valid)
}

/// Each link promises at least one row outside this nonempty page.
fn window_valid(
    total: u64,
    rows: usize,
    more: bool,
    next: &Option<String>,
    previous: &Option<String>,
) -> bool {
    if !pagination_valid(rows, more, next) || !previous.as_deref().is_none_or(cursor_valid) {
        return false;
    }
    let outside = u64::from(more) + u64::from(previous.is_some());
    if outside == 0 {
        total == rows as u64
    } else {
        rows > 0 && total >= rows as u64 + outside
    }
}

pub(crate) fn summary_valid(env: &OverviewSummaryEnvelope, scope: &Scope) -> bool {
    let page = &env.tickets_page;
    env.schema_version == 1
        && (page.tickets_available || page.requests_available)
        && (page.requests_available || page.tasks.iter().all(|row| row.request_count.is_none()))
        && (page.tickets_available
            || page
                .overview_requests
                .iter()
                .all(|row| row.task_key.is_none()))
        && summary_tickets_valid(page, scope)
        && summary_requests_valid(page, scope)
}

fn summary_tickets_valid(page: &OverviewSummaryPage, scope: &Scope) -> bool {
    if !page.tickets_available {
        return page.tasks.is_empty()
            && (page.matched_count.is_empty() || page.matched_count == "0")
            && !page.has_more
            && page.next_cursor.is_none()
            && page.previous_cursor.is_none();
    }
    let Some(total) = decimal_u64(&page.matched_count) else {
        return false;
    };
    window_valid(
        total,
        page.tasks.len(),
        page.has_more,
        &page.next_cursor,
        &page.previous_cursor,
    ) && unique_items(
        page.tasks
            .iter()
            .map(|t| (t.project_id.as_str(), t.id.as_str())),
        MAX_ROWS,
    ) && page.tasks.iter().all(|t| ticket_summary_valid(t, scope))
}

fn summary_requests_valid(page: &OverviewSummaryPage, scope: &Scope) -> bool {
    if !page.requests_available {
        return page.overview_requests.is_empty()
            && (page.overview_request_count.is_empty() || page.overview_request_count == "0")
            && page.overview_snoozed_count.is_none()
            && page.overview_actionable_count.is_none();
    }
    let Some(total) = decimal_u64(&page.overview_request_count) else {
        return false;
    };
    request_counts_valid(page, total)
        && total >= page.overview_requests.len() as u64
        && unique_items(
            page.overview_requests
                .iter()
                .map(|r| (r.project_id.as_str(), r.id.as_str())),
            MAX_REQUEST_PREVIEWS,
        )
        && page
            .overview_requests
            .iter()
            .all(|r| request_row_valid(r, scope))
}

fn request_counts_valid(page: &OverviewSummaryPage, total: u64) -> bool {
    let snoozed = page.overview_snoozed_count.as_deref();
    let actionable = page.overview_actionable_count.as_deref();
    match (snoozed, actionable) {
        (None, None) => true,
        (Some(raw), None) | (None, Some(raw)) => decimal_u64(raw).is_some_and(|n| n <= total),
        (Some(s), Some(a)) => {
            decimal_u64(s)
                .zip(decimal_u64(a))
                .and_then(|(s, a)| s.checked_add(a))
                == Some(total)
        }
    }
}

fn ticket_summary_valid(row: &TicketSummary, scope: &Scope) -> bool {
    scope.includes(&row.project_id)
        && revision_valid(&row.revision)
        && row.waits_for.as_ref().is_none_or(|dependency| {
            dependency.project_id == row.project_id
                && id_valid(&dependency.id)
                && id_valid(&dependency.key)
                && id_valid(&dependency.status_category)
        })
        && [
            &row.id,
            &row.key,
            &row.status_id,
            &row.status_category,
            &row.readiness,
        ]
        .into_iter()
        .all(|value| id_valid(value))
}

pub(crate) fn project_count_valid(row: &ProjectCountRow, scope: &Scope) -> bool {
    row.id == row.project_id
        && scope.includes(&row.project_id)
        && decimal_u64(&row.ticket_count).is_some()
}

pub(crate) fn ticket_row_valid(row: &OverviewTicketRow, scope: &Scope) -> bool {
    scope.includes(&row.project_id)
        && id_valid(&row.id)
        && id_valid(&row.key)
        && revision_valid(&row.revision)
        && id_valid(&row.status_id)
        && id_valid(&row.category)
        && id_valid(&row.readiness)
        && row.attempt.as_ref().is_none_or(attempt_valid)
}

fn attempt_valid(attempt: &ActiveAttemptRow) -> bool {
    id_valid(&attempt.phase)
        && matches!(
            attempt.state.as_str(),
            "active" | "owner" | "ended" | "revoked" | "unknown"
        )
        && attempt
            .handler
            .as_deref()
            .is_none_or(|h| !h.is_empty() && h.chars().count() <= 128)
        && attempt
            .provider
            .as_deref()
            .is_none_or(|p| id_valid(p) && p.len() <= 64)
        && attempt
            .last_checkpoint
            .as_deref()
            .is_none_or(|ts| !ts.is_empty() && ts.len() <= 64)
        && attempt
            .waiting_for_resource
            .as_deref()
            .is_none_or(|w| !w.is_empty() && w.chars().count() <= 200)
}

pub(crate) fn review_row_valid(row: &RecentReviewRow, scope: &Scope) -> bool {
    scope.includes(&row.project_id)
        && id_valid(&row.id)
        && id_valid(&row.task_id)
        && id_valid(&row.key)
        && id_valid(&row.verdict)
        && !row.created_at.is_empty()
}

fn request_row_valid(row: &OverviewRequestRow, scope: &Scope) -> bool {
    scope.includes(&row.project_id)
        && id_valid(&row.id)
        && matches!(row.kind.as_str(), "request" | "media")
        && !row.title.is_empty()
        && id_valid(&row.state)
        && !row.project_name.is_empty()
        && row.task_key.as_deref().is_none_or(id_valid)
}
