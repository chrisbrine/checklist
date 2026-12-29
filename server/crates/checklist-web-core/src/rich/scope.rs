use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    #[serde(default)]
    pub(super) allowed_projects: AllowedProjects,
    #[serde(default)]
    pub(super) use_stored_projects: bool,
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
        scope_projects_valid(
            &self.allowed_projects,
            self.use_stored_projects,
            &self.project_id,
        ) && optional_id(&self.parent_id)
            && optional_id(&self.machine_id)
            && optional_id(&self.object_id)
            && matches!(
                self.part.as_deref(),
                None | Some("directions" | "tickets" | "members")
            )
    }

    pub(super) fn includes(&self, project: &str) -> bool {
        scope_includes(
            &self.allowed_projects,
            self.use_stored_projects,
            &self.project_id,
            project,
        )
    }

    pub(super) fn parent(&self, id: &str) -> bool {
        id_valid(id) && self.parent_id.as_deref() == Some(id)
    }
}

pub(super) fn read_change(payload: &str, selected: &str) -> Decoded {
    if payload.len() > 4096 {
        return Err(error());
    }
    let scope = parse_scope(selected)?;
    let change: Change = json_input::decode(payload.as_bytes()).map_err(|_| error())?;
    if !change.valid()
        || (!change.is_installation_integration() && !scope.includes(&change.project_id))
    {
        return Err(error());
    }
    serde_json::to_string(&change).map_err(|_| error())
}
