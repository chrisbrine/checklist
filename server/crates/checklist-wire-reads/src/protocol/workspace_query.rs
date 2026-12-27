//! Query parameter rules for CL-865 workspace read surfaces.

use super::{ReadKind, ReadQuery};

/// All focused Overview group names alongside their preview batch ceilings.
pub const OVERVIEW_SURFACES: [(&str, usize); 8] = [
    ("project_counts", 20),
    ("needs_pickup", 5),
    ("needs_review", 5),
    ("needs_active", 5),
    ("needs_quiet", 5),
    ("needs_recovery", 5),
    ("recent_reviews", 12),
    ("completed_since", 20),
];

/// True when `surface` is `"overview"` or one of the 8 focused Overview groups.
pub fn overview_surface_valid(surface: &str) -> bool {
    surface == "overview" || OVERVIEW_SURFACES.iter().any(|(name, _)| *name == surface)
}

/// Portable syntax guard for an ISO-8601 UTC instant (`YYYY-MM-DDTHH:MM:SS[.fff]Z`).
/// PostgreSQL validates calendar bounds before query execution.
pub fn since_valid(value: &str) -> bool {
    (20..=40).contains(&value.len())
        && value.is_ascii()
        && value.contains('T')
        && value.ends_with('Z')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'-' | b':' | b'.' | b'T' | b'Z'))
}

pub(super) fn selector(kind: ReadKind, key: &str, value: &str) -> bool {
    use ReadKind::*;
    match (kind, key) {
        (Roster | Agents, "view") => value == "work",
        (Project, "view") => value == "info",
        (WorkspaceOverview, "surface") => overview_surface_valid(value),
        (WorkspaceOverview, "since") => since_valid(value),
        _ => false,
    }
}

pub(super) fn cross_check(kind: ReadKind, query: &ReadQuery) -> bool {
    match kind {
        ReadKind::Project => query.has("view") && query.has("more"),
        ReadKind::WorkspaceOverview => overview_invalid(query),
        _ => false,
    }
}

fn overview_invalid(query: &ReadQuery) -> bool {
    let Some(surface) = query.get("surface") else {
        return true;
    };
    let all = surface == "overview";
    let digest = surface == "completed_since";
    (all && (query.has("limit") || query.has("cursor")))
        || (digest && !query.has("since"))
        || (!all && !digest && query.has("since"))
}
