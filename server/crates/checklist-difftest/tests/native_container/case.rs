//! One store with an enrolled container machine and a conversation with one subagent.

use super::fixtures::{
    Fixture, Key, MACHINE_ID, add_other_project_workspace, machine_approval, native_binding,
};
use super::http::Http;
use checklist_api_identity::host_attestation;
use checklist_domain::identity::{BrokerBinding, Permission};
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::AgentEnroll;
use serde_json::Value;
use uuid::Uuid;

pub fn container_binding(provider: &str) -> BrokerBinding {
    let mut binding = native_binding();
    binding.provider = provider.into();
    binding.binding_scope = format!("{provider}_container");
    binding.conversation = Uuid::new_v4().to_string();
    binding
}

pub struct Case {
    pub fixture: Fixture,
    pub http: Http,
    pub key: Key,
    pub machine: Credentials,
    pub binding: BrokerBinding,
    pub root: Credentials,
    pub child: Credentials,
}

impl Case {
    pub async fn new(provider: &str, sibling: bool, all_projects: bool) -> Self {
        Self::with_key(provider, sibling, all_projects, Key::new()).await
    }

    pub async fn with_key(provider: &str, sibling: bool, all_projects: bool, key: Key) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let http = Http::start(&fixture).await;
        let mut binding = container_binding(provider);
        binding.roles = ["worker".into()].into();
        binding.capabilities = ["full".into()].into();
        let mut approval = machine_approval(Permission::Write);
        approval.all_projects = all_projects;
        approval.providers = [provider.into()].into();
        let primary = &mut approval.workspaces[0];
        primary.binding_scope.clone_from(&binding.binding_scope);
        primary.capabilities.clone_from(&binding.capabilities);
        if sibling {
            add_other_project_workspace(&mut approval);
        }
        let machine = fixture
            .enroll_approved_machine(MACHINE_ID, &key, approval)
            .await;
        let root = enroll(&fixture, &machine, &key, &binding).await;
        let child = enroll(
            &fixture,
            &machine,
            &key,
            &child_binding(&binding, &root, "first"),
        )
        .await;
        Self {
            fixture,
            http,
            key,
            machine,
            binding,
            root,
            child,
        }
    }
}

pub fn assert_project_ids(body: &Value, expected: &[&str]) {
    let rows = body["data"]["projects"].as_array().expect("project list");
    assert_eq!(rows.len(), expected.len(), "{body}");
    for project in expected {
        let present = rows.iter().any(|row| row["id"] == *project);
        assert!(present, "{project}: {rows:?}");
    }
}

pub fn child_binding(root: &BrokerBinding, parent: &Credentials, id: &str) -> BrokerBinding {
    let mut binding = root.clone();
    binding.subagent = Some(id.into());
    binding.parent_session = Some(parent.issuer_id.clone());
    binding
}

pub async fn enroll(
    f: &Fixture,
    machine: &Credentials,
    key: &Key,
    binding: &BrokerBinding,
) -> Credentials {
    let mut envelope = host_attestation::challenge(&f.service, &machine.access_token, binding)
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    host_attestation::enroll(
        &f.service,
        &machine.access_token,
        AgentEnroll {
            challenge_id: envelope.challenge_id,
            command_id: envelope.command_id,
            binding: binding.clone(),
            signature: key.sign(&envelope),
        },
    )
    .await
    .unwrap()
}
