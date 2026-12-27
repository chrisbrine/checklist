use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    #[serde(default)]
    pub(super) allowed_projects: Vec<String>,
    pub(super) project_id: Option<String>,
    pub(super) parent_id: Option<String>,
    pub(super) machine_id: Option<String>,
    /// The item of a read that names a round and an item, or a ticket and a submission.
    pub(super) object_id: Option<String>,
    /// The list of a detail reply that this read continues: `directions`, `tickets` or `members`.
    pub(super) part: Option<String>,
    pub(super) kind: Option<String>,
    pub(super) answer_id: Option<String>,
}

impl Scope {
    pub(super) fn valid(&self) -> bool {
        bounded_unique(
            self.allowed_projects.iter().map(String::as_str),
            MAX_PROJECTS,
        ) && optional_id(&self.project_id)
            && optional_id(&self.parent_id)
            && optional_id(&self.machine_id)
            && optional_id(&self.object_id)
            && matches!(
                self.part.as_deref(),
                None | Some("directions" | "tickets" | "members")
            )
            && (self.allowed_projects.is_empty()
                || self
                    .project_id
                    .as_ref()
                    .is_none_or(|p| self.allowed_projects.contains(p)))
    }

    pub(super) fn includes(&self, project: &str) -> bool {
        id_valid(project)
            && match &self.project_id {
                Some(selected) => selected == project,
                None => self.allowed_projects.iter().any(|id| id == project),
            }
    }

    pub(super) fn parent(&self, id: &str) -> bool {
        id_valid(id) && self.parent_id.as_deref() == Some(id)
    }
}

pub(super) fn read_change(payload: &str, selected: &str) -> Decoded {
    if payload.len() > 4096 || selected.len() > SCOPE_BYTES {
        return Err(error());
    }
    let scope: Scope = json_input::decode(selected.as_bytes()).map_err(|_| error())?;
    let change: Change = json_input::decode(payload.as_bytes()).map_err(|_| error())?;
    if !scope.valid()
        || !change.valid()
        || (!change.is_installation_integration() && !scope.includes(&change.project_id))
    {
        return Err(error());
    }
    serde_json::to_string(&change).map_err(|_| error())
}
