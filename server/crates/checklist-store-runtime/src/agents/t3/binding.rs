use super::{ApprovedBinding, T3};
use crate::{Error, identity::OperatorAuthority};
use checklist_store_agent_service::agents::t3 as service;
impl T3 {
    pub async fn approve_binding(
        &self,
        authority: &OperatorAuthority,
        project: &str,
        input: &ApprovedBinding,
    ) -> Result<(), Error> {
        self.identity.require_operator(authority)?;
        service::approve_binding(&self.identity.store.primary, project, input).await
    }
    pub async fn revoke_binding(
        &self,
        authority: &OperatorAuthority,
        project: &str,
        workspace: &str,
    ) -> Result<(), Error> {
        self.identity.require_operator(authority)?;
        service::revoke_binding(&self.identity.store.primary, project, workspace).await
    }
}
