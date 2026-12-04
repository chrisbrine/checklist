use super::{
    AgentAction, AuthError, IdentityService,
    owner::{check_agent_project, project_generation},
};
use crate::{
    admission::Scope,
    base::Lane,
    owner_settings_slice::{View, view},
};
use checklist_domain::{
    identity::{Audience, Permission},
    owner_settings_slice::GET,
};

impl IdentityService {
    pub(crate) async fn read_project_settings(
        &self,
        access: &str,
        project: &str,
    ) -> Result<View, AuthError> {
        let (mut tx, installation) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(
                &mut tx,
                access,
                Audience::Agent,
                installation.authority_epoch,
            )
            .await?;
        let grant_generation = project_generation(&mut tx, &subject, project).await?;
        let action = AgentAction {
            method: GET,
            capability: "settings_read",
            role: "worker",
            permission: Permission::Read,
        };
        let scope = Scope::Project {
            id: project,
            grant_generation,
        };
        match check_agent_project(&mut tx, &subject, scope, action).await {
            Ok(()) => (),
            Err(crate::Error::Unauthorized) => {
                check_agent_project(
                    &mut tx,
                    &subject,
                    scope,
                    AgentAction {
                        role: "reviewer",
                        ..action
                    },
                )
                .await?;
            }
            Err(error) => return Err(error.into()),
        }
        let settings = view(&mut tx, project, subject.issuer_id()).await?;
        tx.commit().await?;
        Ok(settings)
    }
}
