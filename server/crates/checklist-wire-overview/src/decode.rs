use crate::dto::{
    GroupPage, OverviewEnvelope, OverviewSummaryEnvelope, OverviewTicketRow, ProjectCountRow,
    ProjectInfo, RecentReviewRow,
};
use crate::project::project_info_valid;
use crate::validate::{
    focused_group_valid, overview_valid, project_count_valid, review_row_valid, summary_valid,
    ticket_row_valid,
};
use checklist_wire_reads::json_input;
use checklist_wire_reads::protocol::{
    AllowedProjects, PAGE_BYTES, decode_envelope, decode_envelope_with_scope, dto::Detail,
    scope_includes, scope_projects_valid,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const INVALID: &str = "Invalid or out-of-scope Checklist overview projection";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    #[serde(default)]
    allowed_projects: AllowedProjects,
    #[serde(default)]
    use_stored_projects: bool,
    project_id: Option<String>,
    surface: Option<String>,
}

impl Scope {
    fn valid(&self) -> bool {
        scope_projects_valid(
            &self.allowed_projects,
            self.use_stored_projects,
            &self.project_id,
        )
    }

    pub(crate) fn includes(&self, project: &str) -> bool {
        scope_includes(
            &self.allowed_projects,
            self.use_stored_projects,
            &self.project_id,
            project,
        )
    }
}

pub fn decode_workspace_overview(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<OverviewEnvelope>(body, selected, overview_valid)
}

pub fn decode_workspace_overview_group(body: &str, selected: &str) -> Result<String, &'static str> {
    let scope = parse_scope(selected)?;
    let surface = scope.surface.as_deref().ok_or(INVALID)?;
    match surface {
        "project_counts" => {
            decode_with_scope::<GroupPage<ProjectCountRow>>(body, &scope, |p, s| {
                focused_group_valid(
                    p,
                    "project_counts",
                    |r| (&r.project_id, &r.id),
                    |r| project_count_valid(r, s),
                )
            })
        }
        "recent_reviews" => {
            decode_with_scope::<GroupPage<RecentReviewRow>>(body, &scope, |p, s| {
                focused_group_valid(
                    p,
                    "recent_reviews",
                    |r| (&r.project_id, &r.id),
                    |r| review_row_valid(r, s),
                )
            })
        }
        "needs_pickup" | "needs_review" | "needs_active" | "needs_quiet" | "needs_recovery"
        | "completed_since" => {
            decode_with_scope::<GroupPage<OverviewTicketRow>>(body, &scope, |p, s| {
                focused_group_valid(
                    p,
                    surface,
                    |r| (&r.project_id, &r.id),
                    |r| ticket_row_valid(r, s),
                )
            })
        }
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
    if scope.valid() {
        Ok(scope)
    } else {
        Err(INVALID)
    }
}

fn decode<T: DeserializeOwned + Serialize>(
    body: &str,
    selected: &str,
    validate: impl FnOnce(&T, &Scope) -> bool,
) -> Result<String, &'static str> {
    decode_envelope(body, selected, PAGE_BYTES, INVALID, Scope::valid, validate)
}

fn decode_with_scope<T: DeserializeOwned + Serialize>(
    body: &str,
    scope: &Scope,
    validate: impl FnOnce(&T, &Scope) -> bool,
) -> Result<String, &'static str> {
    decode_envelope_with_scope(body, scope, PAGE_BYTES, INVALID, validate)
}
