use crate::decode::Scope;
use crate::dto::{
    ActiveAttemptRow, GroupPage, OverviewEnvelope, OverviewRequestRow, OverviewSummaryEnvelope,
    OverviewSummaryPage, OverviewTicketRow, ProjectCountRow, ProjectInfo, RecentReviewRow,
};
use checklist_wire_reads::browser_selector;
use checklist_wire_reads::protocol::{
    MAX_ROWS, bounded_unique, cursor_valid, decimal_u64, digest_valid,
    dto::{DefaultView, TicketSummary},
    id_valid, pagination_valid, revision_valid, unique_items,
};

const MAX_DISPLAY_STRINGS: usize = 64;
const MAX_DISPLAY_CHARS: usize = 256;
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
    group_rows_valid(page, surface, cap, key, valid)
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
        && total >= rows.len() as u64
        && pagination_valid(rows.len(), has_more, &page.next_cursor)
        && page.previous_cursor.as_deref().is_none_or(cursor_valid)
        && unique_items(rows.iter().map(key), cap)
        && rows.iter().all(valid)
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
    decimal_u64(&page.matched_count).is_some_and(|n| n >= page.tasks.len() as u64)
        && pagination_valid(page.tasks.len(), page.has_more, &page.next_cursor)
        && page.previous_cursor.as_deref().is_none_or(cursor_valid)
        && unique_items(
            page.tasks
                .iter()
                .map(|t| (t.project_id.as_str(), t.id.as_str())),
            MAX_ROWS,
        )
        && page.tasks.iter().all(|t| ticket_summary_valid(t, scope))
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

pub(crate) fn project_info_valid(row: &ProjectInfo, scope: &Scope) -> bool {
    project_fields_valid(row)
        && scope.includes(&row.id)
        && revision_valid(&row.revision)
        && browser_selector::decode(&row.selector).as_ref() == Some(&row.id)
        && bounded_unique(row.pinned_decisions.iter().map(|d| d.id.as_str()), 1000)
        && row.icon.as_ref().is_none_or(|icon| {
            revision_valid(&icon.version)
                && digest_valid(&icon.sha256)
                && icon.object_id.as_deref().is_none_or(id_valid)
        })
}

fn project_fields_valid(row: &ProjectInfo) -> bool {
    if let Some(view) = &row.default_view {
        return default_view_valid(view) && !has_info_fields(row);
    }
    row.key_prefix
        .as_deref()
        .is_none_or(|k| id_valid(k) && k.len() <= 12)
        && row
            .symbol
            .as_deref()
            .is_none_or(|s| id_valid(s) && s.len() <= 64)
        && optional_display_string(row.origin.as_deref())
        && optional_display_string(row.workspace_label.as_deref())
        && [&row.required_gates, &row.overrides, &row.cleanup]
            .into_iter()
            .all(display_list_valid)
}

fn has_info_fields(row: &ProjectInfo) -> bool {
    row.key_prefix.is_some()
        || row.symbol.is_some()
        || row.origin.is_some()
        || row.workspace_label.is_some()
        || row.required_gates.is_some()
        || row.overrides.is_some()
        || row.cleanup.is_some()
}

fn default_view_valid(view: &DefaultView) -> bool {
    matches!(view.group_by.as_str(), "status" | "epic" | "none")
        && matches!(
            view.order_by.as_str(),
            "manual" | "priority" | "updated_desc"
        )
}

fn optional_display_string(value: Option<&str>) -> bool {
    value.is_none_or(display_string_valid)
}

fn display_string_valid(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= MAX_DISPLAY_CHARS && !value.contains('\0')
}

fn display_list_valid(items: &Option<Vec<String>>) -> bool {
    items.as_deref().is_none_or(|list| {
        list.len() <= MAX_DISPLAY_STRINGS && list.iter().all(|s| display_string_valid(s))
    })
}
