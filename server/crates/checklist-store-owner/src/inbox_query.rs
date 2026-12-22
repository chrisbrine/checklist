use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceQuery {
    pub surface: String,
    pub owner_inbox_status: Option<String>,
    pub owner_inbox_kind: Option<String>,
    pub owner_inbox_id: Option<String>,
    pub owner_inbox_project_id: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

impl WorkspaceQuery {
    /// The list this query selects: a status, `legacy` or `media`.
    pub fn view(&self) -> Result<&str, Error> {
        if self.surface != "requests" || !(1..=50).contains(&self.limit.unwrap_or(50)) {
            return Err(Error::InvalidInput);
        }
        let status = match self.owner_inbox_status.as_deref() {
            None => "legacy",
            Some(status @ ("open" | "snoozed" | "answered")) => status,
            _ => return Err(Error::InvalidInput),
        };
        if self.owner_inbox_kind.as_deref() == Some("media") {
            return self.media_view(status);
        }
        let selected = self.owner_inbox_kind.is_some()
            || self.owner_inbox_id.is_some()
            || self.owner_inbox_project_id.is_some();
        if selected && (status != "open" || !self.one_approval()) {
            return Err(Error::InvalidInput);
        }
        Ok(status)
    }

    fn one_approval(&self) -> bool {
        let project = self.owner_inbox_project_id.as_deref();
        self.owner_inbox_kind.as_deref() == Some("approval")
            && self.owner_inbox_id.as_deref().is_some_and(identifier_valid)
            && project.is_none_or(identifier_valid)
            && self.cursor.is_none()
    }

    /// Pending media decisions are their own list. Needs You never mixes them in.
    fn media_view(&self, status: &str) -> Result<&'static str, Error> {
        if status != "open"
            || self.owner_inbox_id.is_some()
            || self.owner_inbox_project_id.is_some()
        {
            return Err(Error::InvalidInput);
        }
        Ok("media")
    }
}

/// The row status that a [`WorkspaceQuery::view`] lists.
pub fn row_status(view: &str) -> &str {
    match view {
        "legacy" | "media" => "open",
        status => status,
    }
}
