//! Shared workspace read predicates and SQL shared by owner, project, people and overview stores.

mod activity;
mod overview;
pub mod related_text;
mod summary;
pub mod ticket_page;

#[cfg(test)]
mod tests;

pub use activity::{ACTIVITY_SQL, MAX_ACTIVITY_ROWS, MAX_SEARCH_BYTES, validate_activity_filter};
pub use overview::{
    OVERVIEW_SQL, OVERVIEW_SURFACES, OverviewGroupRow, overview_surface, requested_surfaces,
    scoped_projects, validate_since,
};
pub use summary::{OWNER_VISIBLE_MESSAGE_SQL, SUMMARY_REQUESTS_SQL, overview_requests_preview};

/// Explicit selection audience kept distinct across owner and browser workspace projections.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionAudience {
    Owner,
    Browser,
}

/// Validate and normalize a JSON row through its typed DTO schema.
pub fn typed_row<T: serde::de::DeserializeOwned + serde::Serialize>(
    value: serde_json::Value,
) -> Result<serde_json::Value, checklist_store_core::Error> {
    let parsed: T =
        serde_json::from_value(value).map_err(|_| checklist_store_core::Error::Conflict)?;
    serde_json::to_value(parsed).map_err(|_| checklist_store_core::Error::Conflict)
}
