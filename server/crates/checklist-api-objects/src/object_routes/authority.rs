use super::{AgentAction, Caller, Failure, IdentityService};

impl Caller<'_> {
    pub(super) async fn action(
        &self,
        identity: &IdentityService,
        project: &str,
        action: AgentAction,
    ) -> Result<AgentAction, Failure> {
        let issuer = self.issuer(
            action.capability,
            action.permission == checklist_domain::identity::Permission::Write,
        );
        if issuer.owner {
            return Ok(action);
        }
        use checklist_domain::identity::Permission;
        let own_reader_release =
            (action.method == "attachment_read_release").then_some(AgentAction {
                capability: "attachment_read",
                permission: Permission::Read,
                ..action
            });
        let actions: Vec<_> = std::iter::once(action)
            .chain(own_reader_release)
            .flat_map(|action| {
                issuer
                    .roles()
                    .iter()
                    .map(move |&role| AgentAction { role, ..action })
            })
            .collect();
        Ok(identity
            .agent_project_action(self.access, project, &actions)
            .await?)
    }
}
