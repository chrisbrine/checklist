use super::core::{OTHER_PROJECT, PROJECT, native_binding};
use checklist_domain::identity::{
    BrokerBinding, Digest, MachineApproval, Permission, WorkspaceApproval,
};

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

/// Approve a second workspace for `OTHER_PROJECT`, a copy of the first approved one.
pub fn add_other_project_workspace(approval: &mut MachineApproval) {
    let mut secondary = approval.workspaces[0].clone();
    secondary.project_id = OTHER_PROJECT.into();
    secondary.id = "second-workspace".into();
    secondary.root_ref = "second-root".into();
    secondary.root_fingerprint = Digest::hash(b"secondary fixture root");
    approval.workspaces.push(secondary);
}
