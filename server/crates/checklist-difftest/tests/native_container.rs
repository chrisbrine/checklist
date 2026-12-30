//! 10A container host proof level. All grants and conversations are fixture data.

#[path = "native_container/case.rs"]
pub mod case;
#[path = "native_container/claim.rs"]
pub mod claim;
#[path = "native_container/cross_project.rs"]
mod cross_project;
pub use checklist_difftest_support::identity as fixtures;
#[path = "native_container/http.rs"]
pub mod http;
pub use checklist_difftest_support::identity::loopback as loopback;
pub use checklist_difftest_support::browser::reader as reader;

use checklist_api_identity::host_attestation;
use checklist_domain::identity::{
    BrokerBinding, ConversationProofTarget, Digest, Permission, encode_secret,
};
use checklist_store_identity::Credentials;
use case::container_binding;
use fixtures::{Fixture, Key, MACHINE_ID, PROJECT, machine_approval, sign_command};
use serde_json::{Value, json};
use uuid::Uuid;

async fn container_machine(f: &Fixture, binding: &BrokerBinding) -> (Key, Credentials) {
    let mut approval = machine_approval(Permission::Write);
    approval.providers = [binding.provider.clone()].into();
    approval.workspaces[0].binding_scope = binding.binding_scope.clone();
    let key = Key::new();
    let machine = f.enroll_approved_machine(MACHINE_ID, &key, approval).await;
    (key, machine)
}

async fn roster_item(f: &Fixture, session: &str) -> Value {
    sqlx::query_scalar(
        "SELECT item FROM checklist.agents_roster_sessions WHERE project_id=$1 AND session_id=$2",
    )
    .bind(PROJECT)
    .bind(session)
    .fetch_one(&f.pool)
    .await
    .unwrap()
}

#[checklist_test_pg::pg_test]
async fn container_scope_shows_container_proof_in_session_list_and_roster() {
    // One fixture for each provider: a machine ID enrolls once in one store.
    for provider in ["claude", "codex"] {
        let f = Fixture::new().await;
        f.store.prepare_event_window().await.unwrap();
        let binding = container_binding(provider);
        let (key, machine) = container_machine(&f, &binding).await;
        let worker = f.agent(&key, &machine, &binding).await;
        let key = checklist_store_activity_service::activity::CursorKey::new(1, [1; 32]);
        let sessions = f
            .service
            .session_list(&f.owner.access_token, PROJECT, &json!({}), &key)
            .await
            .unwrap();
        let session = sessions["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["id"] == worker.issuer_id)
            .cloned()
            .unwrap();
        assert_eq!(session["proof_level"], "container_host", "{provider}");
        let item = roster_item(&f, &worker.issuer_id).await;
        assert_eq!(item["proof_level"], "container_host");
        let label = item["label"].as_str().unwrap();
        assert!(label.ends_with(" · Container proof"), "{label}");
    }
}

#[checklist_test_pg::pg_test]
async fn container_scope_refuses_mismatched_or_unproven_bindings() {
    let f = Fixture::new().await;
    let binding = container_binding("claude");
    let (_, machine) = container_machine(&f, &binding).await;
    let token = &machine.access_token;
    let mut refused = Vec::new();
    let mut wrong_provider = binding.clone();
    wrong_provider.binding_scope = "codex_container".into();
    refused.push(wrong_provider);
    for conversation in ["", "conversation-1", "00000000-0000-0000-0000-000000000000"] {
        let mut no_session = binding.clone();
        no_session.conversation = conversation.into();
        refused.push(no_session);
    }
    let mut subagent = binding.clone();
    subagent.subagent = Some("child".into());
    subagent.parent_session = Some("parent".into());
    refused.push(subagent);
    let mut other_workspace = binding.clone();
    other_workspace.root_ref = "different-root".into();
    refused.push(other_workspace);
    for case in &refused {
        let result = host_attestation::challenge(&f.service, token, case).await;
        assert!(
            result.is_err(),
            "{} {}",
            case.binding_scope,
            case.conversation
        );
    }
    assert!(
        host_attestation::challenge(&f.service, token, &binding)
            .await
            .is_ok()
    );
}

#[checklist_test_pg::pg_test]
async fn container_issuer_revoke_refuses_a_new_conversation() {
    let f = Fixture::new().await;
    let binding = container_binding("codex");
    let (_, machine) = container_machine(&f, &binding).await;
    let args = json!({"issuer_id": machine.issuer_id});
    let signed = sign_command(&f, "POST /v1/auth/issuers/{id}/revoke", None, &args).await;
    f.service
        .revoke_issuer(&f.owner.access_token, signed.mutation(), &machine.issuer_id)
        .await
        .expect("owner revokes the container issuer");
    let result = host_attestation::challenge(&f.service, &machine.access_token, &binding).await;
    assert!(result.is_err());
}

#[checklist_test_pg::pg_test]
async fn container_issuer_refuses_the_cli_scope() {
    let f = Fixture::new().await;
    let binding = container_binding("claude");
    let (_, machine) = container_machine(&f, &binding).await;
    let mut cli = binding.clone();
    cli.binding_scope = "claude_cli".into();
    let result = host_attestation::challenge(&f.service, &machine.access_token, &cli).await;
    assert!(result.is_err());
}

#[checklist_test_pg::pg_test]
async fn container_binding_refuses_a_conversation_proof_target() {
    let f = Fixture::new().await;
    let mut binding = container_binding("claude");
    let (_, machine) = container_machine(&f, &binding).await;
    let target = ConversationProofTarget {
        worker_generation: uuid::Builder::from_custom_bytes([1; 16]).into_uuid(),
        channel_pin: Digest::hash(b"pinned channel"),
        native_target: Digest::hash(b"native target"),
        delivery_attempt: Uuid::new_v4(),
        reported_uuid: None,
        signed_location: None,
    };
    binding.conversation = target.worker_generation.to_string();
    assert!(binding.validate_conversation_proof(&target).is_err());
    let result = f
        .service
        .conversation_proof_challenge(
            &machine.access_token,
            &binding,
            &target,
            &encode_secret(&[91; 32]),
        )
        .await;
    assert!(result.is_err());
}
