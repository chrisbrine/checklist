//! Scoped Agents roster, work-view, Received and Activity read projections (CL-865 1A).

mod activity;
mod activity_page;
mod agents;

#[cfg(test)]
mod tests;

use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_core::Error;
use checklist_store_workspace_queries::SelectionAudience;
use serde_json::Value;

/// Narrow validated read window passed by `checklist-store-project-access`.
pub struct PeopleWindow {
    pub offset: i64,
    pub limit: usize,
}

impl PeopleWindow {
    pub(crate) fn fetch(&self) -> i64 {
        self.limit as i64 + 1
    }
}

/// Transaction-scoped inputs supplied after authority checks in `checklist-store-project-access`.
pub struct PeopleScope<'a> {
    pub kind: ReadKind,
    pub audience: SelectionAudience,
    pub project: Option<&'a str>,
    pub session: Option<&'a str>,
    pub ids: &'a [&'a str],
    pub has_grants: bool,
    pub ticket_ids: Vec<&'a str>,
    pub query: &'a ReadQuery,
}

impl PeopleScope<'_> {
    pub(crate) fn project(&self) -> Result<&str, Error> {
        self.project.ok_or(Error::InvalidInput)
    }

    pub(crate) fn session(&self) -> Result<&str, Error> {
        self.session.ok_or(Error::InvalidInput)
    }

    pub(crate) fn can_read_tickets(&self, project: &str) -> bool {
        self.ticket_ids.contains(&project)
    }

    pub(crate) fn allow_archived(&self) -> bool {
        self.audience == SelectionAudience::Owner
    }
}

/// Opaque authenticated cursor codec supplied by `checklist-store-project-access`.
/// Keeps cursor keys and crypto in project access with zero extra crate dependencies.
pub trait ActivityCursorCodec {
    fn open(&self, normalized_scope: &Value, now: i64, token: &str) -> Result<Vec<u8>, Error>;
    fn seal(&self, normalized_scope: &Value, now: i64, payload: &[u8]) -> Result<String, Error>;
}

pub fn is_people_kind(kind: ReadKind) -> bool {
    matches!(
        kind,
        ReadKind::Roster | ReadKind::Agents | ReadKind::Received | ReadKind::WorkspaceActivity
    )
}

pub use activity::read_activity;
pub use agents::{PeoplePage, message, page, require_session};
