use crate::{
    assembly::{Assembly, binding, json_response},
    identity_fixture::PROJECT,
    linked_round::command_data,
    work_support::worker_intent,
};
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::Value;

pub(super) fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("missing {field}"))
}

pub(super) fn rows<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value[field]
        .as_array()
        .unwrap_or_else(|| panic!("missing {field}"))
}

pub(super) async fn agent(server: &Assembly, name: &str, caps: &[&str]) -> Credentials {
    let (key, machine) = server.approve_machine(name, None, caps).await;
    server
        .enroll(&machine, &key, &binding("worker", name, caps))
        .await
}

pub(super) async fn run(
    server: &Assembly,
    caller: &Credentials,
    method: &str,
    args: Value,
) -> Value {
    let reply = worker_intent(server, caller, method, &args).await;
    command_data(server, caller, method, reply).await
}

pub(super) async fn query(
    server: &Assembly,
    caller: &Credentials,
    path: &str,
    query: &[(&str, &str)],
) -> Value {
    let (_, reply) = json_response(server.get_query(path, caller, query), StatusCode::OK).await;
    assert!(
        reply["error"].is_null(),
        "{path}: {}",
        reply["error"]["code"]
    );
    assert!(!reply["data"].is_null(), "{path} returned no data");
    reply["data"].clone()
}

pub(super) async fn project_query(
    server: &Assembly,
    caller: &Credentials,
    path: &str,
    params: &[(&str, &str)],
) -> Value {
    let mut scoped = vec![("project_id", PROJECT)];
    scoped.extend_from_slice(params);
    query(server, caller, path, &scoped).await
}

pub(super) async fn approve_binding(
    server: &Assembly,
    key: &crate::identity_fixture::Key,
    label: &str,
    binding: &checklist_domain::identity::BrokerBinding,
) -> Credentials {
    use checklist_domain::identity::{MachineApproval, Permission, WorkspaceApproval};
    let approval = MachineApproval {
        host: None,
        providers: [binding.provider.clone()].into(),
        workspaces: vec![WorkspaceApproval {
            id: binding.workspace_id.clone(),
            project_id: PROJECT.into(),
            root_ref: binding.root_ref.clone(),
            root_fingerprint: binding.root_fingerprint,
            binding_scope: binding.binding_scope.clone(),
            permission: Permission::Write,
            capabilities: binding.capabilities.clone(),
        }],
    };
    server
        .db
        .enroll_approved_machine(label, key, approval)
        .await
}
