use crate::dto::{
    GroupPage, OverviewEnvelope, OverviewRequestRow, OverviewSummaryEnvelope, OverviewSummaryPage,
    OverviewTicketRow, ProjectCountRow, ProjectInfo, RecentReviewRow,
};
use checklist_wire_reads::browser_selector;
use checklist_wire_reads::json_input;
use checklist_wire_reads::protocol::{
    MAX_ROWS, PAGE_BYTES, bounded_unique, cursor_valid, decimal_u64, decode_envelope, digest_valid,
    dto::Detail, id_valid, revision_valid, scope_includes, scope_projects_valid, unique_items,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const INVALID: &str = "Invalid or out-of-scope Checklist overview projection";
const MAX_DISPLAY_STRINGS: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    #[serde(default)]
    allowed_projects: Vec<String>,
    project_id: Option<String>,
    surface: Option<String>,
}

impl Scope {
    fn valid(&self) -> bool {
        scope_projects_valid(&self.allowed_projects, &self.project_id)
    }

    fn includes(&self, project: &str) -> bool {
        scope_includes(&self.allowed_projects, &self.project_id, project)
    }
}

pub fn decode_workspace_overview(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<OverviewEnvelope>(body, selected, overview_valid)
}

pub fn decode_workspace_overview_group(body: &str, selected: &str) -> Result<String, &'static str> {
    let scope = parse_scope(selected)?;
    let surface = scope.surface.as_deref().ok_or(INVALID)?;
    match surface {
        "project_counts" => decode::<GroupPage<ProjectCountRow>>(body, selected, |p, s| {
            focused_group_valid(p, "project_counts", |r| (&r.project_id, &r.id), |r| {
                project_count_valid(r, s)
            })
        }),
        "recent_reviews" => decode::<GroupPage<RecentReviewRow>>(body, selected, |p, s| {
            focused_group_valid(p, "recent_reviews", |r| (&r.project_id, &r.id), |r| {
                review_row_valid(r, s)
            })
        }),
        "needs_pickup" | "needs_review" | "needs_active" | "needs_quiet" | "needs_recovery"
        | "completed_since" => decode::<GroupPage<OverviewTicketRow>>(body, selected, |p, s| {
            focused_group_valid(p, surface, |r| (&r.project_id, &r.id), |r| {
                ticket_row_valid(r, s)
            })
        }),
        _ => Err(INVALID),
    }
}

pub fn decode_workspace_summary(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<OverviewSummaryEnvelope>(body, selected, summary_valid)
}

pub fn decode_project_info(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<Detail<ProjectInfo>>(body, selected, |detail, scope| {
        detail.schema_version == 1
            && scope.project_id.is_some()
            && project_info_valid(&detail.item, scope)
    })
}

fn parse_scope(selected: &str) -> Result<Scope, &'static str> {
    if selected.len() > PAGE_BYTES {
        return Err(INVALID);
    }
    let scope: Scope = json_input::decode(selected.as_bytes()).map_err(|_| INVALID)?;
    if scope.valid() { Ok(scope) } else { Err(INVALID) }
}

fn decode<T: DeserializeOwned + Serialize>(
    body: &str,
    selected: &str,
    validate: impl FnOnce(&T, &Scope) -> bool,
) -> Result<String, &'static str> {
    decode_envelope(body, selected, PAGE_BYTES, INVALID, Scope::valid, validate)
}

fn overview_valid(env: &OverviewEnvelope, scope: &Scope) -> bool {
    let g = &env.groups;
    env.schema_version == 1
        && env.workspace_version == 1
        && env.surface == "overview"
        && opt_preview(&g.project_counts, "project_counts", 20, |r| (&r.project_id, &r.id), |r| {
            project_count_valid(r, scope)
        })
        && opt_preview(&g.needs_pickup, "needs_pickup", 5, |r| (&r.project_id, &r.id), |r| {
            ticket_row_valid(r, scope)
        })
        && opt_preview(&g.needs_review, "needs_review", 5, |r| (&r.project_id, &r.id), |r| {
            ticket_row_valid(r, scope)
        })
        && opt_preview(&g.needs_active, "needs_active", 5, |r| (&r.project_id, &r.id), |r| {
            ticket_row_valid(r, scope)
        })
        && opt_preview(&g.needs_quiet, "needs_quiet", 5, |r| (&r.project_id, &r.id), |r| {
            ticket_row_valid(r, scope)
        })
        && opt_preview(&g.needs_recovery, "needs_recovery", 5, |r| (&r.project_id, &r.id), |r| {
            ticket_row_valid(r, scope)
        })
        && opt_preview(&g.recent_reviews, "recent_reviews", 12, |r| (&r.project_id, &r.id), |r| {
            review_row_valid(r, scope)
        })
        && opt_preview(&g.completed_since, "completed_since", 20, |r| (&r.project_id, &r.id), |r| {
            ticket_row_valid(r, scope)
        })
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
        return page.rows.is_empty()
            && page.total.is_none()
            && !page.has_more
            && page.next_cursor.is_none()
            && page.previous_cursor.is_none();
    }
    group_rows_valid(page, surface, cap, key, valid)
}

fn focused_group_valid<T>(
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
    page.surface.as_deref().is_none_or(|s| s == surface)
        && page.rows.len() <= cap
        && total >= page.rows.len() as u64
        && page.has_more == page.next_cursor.is_some()
        && page.next_cursor.as_deref().is_none_or(cursor_valid)
        && page.previous_cursor.as_deref().is_none_or(cursor_valid)
        && unique_items(page.rows.iter().map(key), cap)
        && page.rows.iter().all(valid)
}

fn summary_valid(env: &OverviewSummaryEnvelope, scope: &Scope) -> bool {
    let p = &env.tickets_page;
    env.schema_version == 1
        && (p.tickets_available || p.requests_available)
        && summary_tickets_valid(p, scope)
        && summary_requests_valid(p, scope)
}

fn empty_tickets_slice(p: &OverviewSummaryPage) -> bool {
    p.tasks.is_empty()
        && (p.matched_count.is_empty() || p.matched_count == "0")
        && !p.has_more
        && p.next_cursor.is_none()
        && p.previous_cursor.is_none()
}

fn summary_tickets_valid(p: &OverviewSummaryPage, scope: &Scope) -> bool {
    if !p.tickets_available {
        return empty_tickets_slice(p);
    }
    decimal_u64(&p.matched_count).is_some_and(|n| n >= p.tasks.len() as u64)
        && p.tasks.len() <= MAX_ROWS
        && p.has_more == p.next_cursor.is_some()
        && p.next_cursor.as_deref().is_none_or(cursor_valid)
        && p.previous_cursor.as_deref().is_none_or(cursor_valid)
        && unique_items(p.tasks.iter().map(|t| (t.project_id.as_str(), t.id.as_str())), MAX_ROWS)
        && p.tasks.iter().all(|t| scope.includes(&t.project_id) && id_valid(&t.id) && id_valid(&t.key))
}

fn summary_requests_valid(p: &OverviewSummaryPage, scope: &Scope) -> bool {
    if !p.requests_available {
        return p.overview_requests.is_empty()
            && (p.overview_request_count.is_empty() || p.overview_request_count == "0")
            && p.overview_snoozed_count.is_none()
            && p.overview_actionable_count.is_none();
    }
    decimal_u64(&p.overview_request_count).is_some_and(|n| n >= p.overview_requests.len() as u64)
        && p.overview_requests.len() <= MAX_ROWS
        && p.overview_snoozed_count
            .as_deref()
            .is_none_or(|v| decimal_u64(v).is_some())
        && p.overview_actionable_count
            .as_deref()
            .is_none_or(|v| decimal_u64(v).is_some())
        && unique_items(
            p.overview_requests
                .iter()
                .map(|r| (r.project_id.as_str(), r.id.as_str())),
            MAX_ROWS,
        )
        && p.overview_requests
            .iter()
            .all(|r| request_row_valid(r, scope))
}

fn project_count_valid(row: &ProjectCountRow, scope: &Scope) -> bool {
    row.id == row.project_id && scope.includes(&row.project_id) && decimal_u64(&row.ticket_count).is_some()
}

fn ticket_row_valid(row: &OverviewTicketRow, scope: &Scope) -> bool {
    scope.includes(&row.project_id)
        && id_valid(&row.id)
        && id_valid(&row.key)
        && revision_valid(&row.revision)
        && id_valid(&row.status_id)
        && id_valid(&row.category)
        && id_valid(&row.readiness)
        && row.attempt.as_ref().is_none_or(|a| {
            id_valid(&a.phase)
                && id_valid(&a.state)
                && a.waiting_for_resource
                    .as_deref()
                    .is_none_or(|w| w.chars().count() <= 200)
        })
}

fn review_row_valid(row: &RecentReviewRow, scope: &Scope) -> bool {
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
        && row.task_key.as_deref().is_none_or(id_valid)
}

fn project_info_valid(row: &ProjectInfo, scope: &Scope) -> bool {
    scope.includes(&row.id)
        && revision_valid(&row.revision)
        && browser_selector::decode(&row.selector).as_ref() == Some(&row.id)
        && bounded_unique(row.pinned_decisions.iter().map(|d| d.id.as_str()), 1000)
        && row.icon.as_ref().is_none_or(|icon| {
            revision_valid(&icon.version)
                && digest_valid(&icon.sha256)
                && icon.object_id.as_deref().is_none_or(id_valid)
        })
        && row.default_view.as_ref().is_none_or(|v| {
            matches!(v.group_by.as_str(), "status" | "epic" | "none")
                && matches!(v.order_by.as_str(), "manual" | "priority" | "updated_desc")
        })
        && display_list_valid(&row.required_gates)
        && display_list_valid(&row.overrides)
        && display_list_valid(&row.cleanup)
}

fn display_list_valid(items: &Option<Vec<String>>) -> bool {
    items
        .as_deref()
        .is_none_or(|list| list.len() <= MAX_DISPLAY_STRINGS && list.iter().all(|s| !s.is_empty()))
}
