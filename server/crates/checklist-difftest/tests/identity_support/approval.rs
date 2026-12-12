use super::{PROJECT, native_binding};
use checklist_domain::identity::{BrokerBinding, MachineApproval, Permission, WorkspaceApproval};

pub fn approve_bound_workspace(binding: &BrokerBinding, permission: Permission) -> MachineApproval {
    MachineApproval {
        providers: [binding.provider.clone()].into(),
        workspaces: vec![WorkspaceApproval {
            id: binding.workspace_id.clone(),
            project_id: PROJECT.into(),
            root_ref: binding.root_ref.clone(),
            root_fingerprint: binding.root_fingerprint,
            binding_scope: binding.binding_scope.clone(),
            permission,
            capabilities: binding.capabilities.clone(),
        }],
        host: None,
        all_projects: false,
    }
}

pub fn machine_approval(permission: Permission) -> MachineApproval {
    let mut binding = native_binding();
    binding.capabilities.remove("human_request_answer");
    approve_bound_workspace(&binding, permission)
}
