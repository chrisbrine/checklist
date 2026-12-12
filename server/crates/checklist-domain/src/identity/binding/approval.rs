use super::{
    InvalidIdentity, MachineApproval, WorkspaceApproval, capabilities_valid, capability_valid,
    identifier_valid,
};
use std::collections::BTreeSet;

impl MachineApproval {
    pub fn validate(&self) -> Result<(), InvalidIdentity> {
        if let Some(host) = &self.host {
            host.validate()?;
        }
        if self.providers.is_empty()
            || self.providers.len() > 16
            || !self.providers.iter().all(|name| capability_valid(name))
            || self.workspaces.len() > 32
        {
            return Err(InvalidIdentity);
        }
        let mut ids = BTreeSet::new();
        let mut roots = BTreeSet::new();
        self.workspaces
            .iter()
            .all(|workspace| {
                workspace.valid() && ids.insert(&workspace.id) && roots.insert(&workspace.root_ref)
            })
            .then_some(())
            .ok_or(InvalidIdentity)
    }
}

impl WorkspaceApproval {
    fn valid(&self) -> bool {
        [
            &self.id,
            &self.project_id,
            &self.root_ref,
            &self.binding_scope,
        ]
        .into_iter()
        .all(|value| identifier_valid(value))
            && capabilities_valid(&self.capabilities)
    }
}
