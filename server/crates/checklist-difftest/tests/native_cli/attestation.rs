use crate::{
    host_attestation,
    identity_fixture::{Fixture, Key, PROJECT, native_binding, pair, sign_command},
};
use checklist_domain::identity::{
    Audience, BrokerBinding, EnrollmentPurpose, EnrollmentTarget, KeyPurpose, MachineApproval,
    Permission, Signature, WorkspaceApproval,
};
use checklist_store_identity::{ApprovedEnrollment, Credentials};
use checklist_store_runtime::identity::AgentEnroll;
use serde_json::json;
use uuid::Uuid;

pub(super) async fn approve_machine(
    fixture: &Fixture,
    binding: &BrokerBinding,
) -> (Key, Credentials) {
    let key = Key::new();
    let target = key.target(
        &format!("synthetic-{}", binding.provider),
        KeyPurpose::MachineAttestation,
    );
    let approval = approve_machine_target(fixture, binding, target).await;
    let credentials = pair(&fixture.service, Audience::Machine, &approval, &key).await;
    (key, credentials)
}

pub(super) async fn approve_machine_target(
    fixture: &Fixture,
    binding: &BrokerBinding,
    target: EnrollmentTarget,
) -> ApprovedEnrollment {
    let approval = MachineApproval {
        host: None,
        providers: [binding.provider.clone()].into(),
        workspaces: vec![WorkspaceApproval {
            id: binding.workspace_id.clone(),
            project_id: PROJECT.to_owned(),
            root_ref: binding.root_ref.clone(),
            root_fingerprint: binding.root_fingerprint,
            binding_scope: binding.binding_scope.clone(),
            permission: Permission::Write,
            capabilities: binding.capabilities.clone(),
        }],
    };
    let purpose = EnrollmentPurpose::MachineEnroll;
    let args = json!({"purpose":purpose,"target":target,"machine":approval});
    let signed = sign_command(fixture, "POST /v1/auth/machines/enrollments", None, &args).await;
    let (_, approval) = fixture
        .service
        .approve_enrollment(
            &fixture.owner.access_token,
            signed.mutation(),
            target,
            Some(approval),
            purpose,
        )
        .await
        .expect("signed synthetic machine approval");
    approval.expect("new synthetic machine approval")
}

#[tokio::test]
async fn cli_scopes_use_the_existing_single_use_attestation_and_canonical_session() {
    let fixture = Fixture::new().await;
    for provider in ["claude", "codex"] {
        let mut binding = native_binding();
        binding.provider = provider.to_owned();
        binding.binding_scope = format!("{provider}_cli");
        binding.workspace_id = format!("{provider}-synthetic-root");
        binding.conversation = Uuid::new_v4().to_string();
        let (key, machine) = approve_machine(&fixture, &binding).await;
        assert_refused_bindings(&fixture, &machine, &binding).await;
        let worker = enroll_exact_binding(&fixture, &machine, &key, &binding).await;
        assert_exact_refresh(&fixture, &worker, &key, &binding).await;
        let (challenge_id, command_id, signature) =
            attestation(&fixture, &machine, &key, &binding).await;
        let resumed = host_attestation::enroll(
            &fixture.service,
            &machine.access_token,
            AgentEnroll {
                challenge_id,
                command_id,
                signature: Signature::parse(&signature).expect("fixture signature"),
                binding: binding.clone(),
            },
        )
        .await
        .expect("a fresh attestation reuses the canonical session");
        assert_eq!(worker.issuer_id, resumed.issuer_id);
    }
}

async fn assert_refused_bindings(
    fixture: &Fixture,
    machine: &Credentials,
    binding: &BrokerBinding,
) {
    let mut wrong_provider = binding.clone();
    wrong_provider.provider = "unexpected".to_owned();
    let mut nested = binding.clone();
    nested.subagent = Some(Uuid::new_v4().to_string());
    nested.parent_session = Some(Uuid::new_v4().to_string());
    let mut registry = binding.clone();
    registry.conversation = "workspace-registry-row".to_owned();
    for tampered in [wrong_provider, nested, registry] {
        assert!(
            host_attestation::challenge(&fixture.service, &machine.access_token, &tampered)
                .await
                .is_err()
        );
    }
    let mut wrong_workspace = binding.clone();
    wrong_workspace.root_ref = "different-root".to_owned();
    assert!(
        host_attestation::challenge(&fixture.service, &machine.access_token, &wrong_workspace)
            .await
            .is_err()
    );
}

async fn attestation(
    fixture: &Fixture,
    machine: &Credentials,
    key: &Key,
    binding: &BrokerBinding,
) -> (Uuid, Uuid, String) {
    let proof = host_attestation::challenge(&fixture.service, &machine.access_token, binding)
        .await
        .expect("challenge for the approved scope");
    let mut envelope = proof.envelope;
    envelope.command_id = Uuid::new_v4();
    (
        envelope.challenge_id,
        envelope.command_id,
        key.wire_signature(&envelope),
    )
}

async fn enroll_exact_binding(
    fixture: &Fixture,
    machine: &Credentials,
    key: &Key,
    binding: &BrokerBinding,
) -> Credentials {
    let (challenge_id, command_id, signature) = attestation(fixture, machine, key, binding).await;
    let request = |binding| AgentEnroll {
        challenge_id,
        command_id,
        binding,
        signature: Signature::parse(&signature).expect("fixture signature"),
    };
    let mut sibling = binding.clone();
    sibling.conversation = Uuid::new_v4().to_string();
    assert!(
        host_attestation::enroll(&fixture.service, &machine.access_token, request(sibling))
            .await
            .is_err()
    );
    let worker = host_attestation::enroll(
        &fixture.service,
        &machine.access_token,
        request(binding.clone()),
    )
    .await
    .expect("exact signed conversation");
    assert!(
        host_attestation::enroll(
            &fixture.service,
            &machine.access_token,
            request(binding.clone()),
        )
        .await
        .is_err()
    );
    worker
}

async fn assert_exact_refresh(
    fixture: &Fixture,
    worker: &Credentials,
    key: &Key,
    binding: &BrokerBinding,
) {
    let proof = fixture
        .service
        .refresh_challenge(&worker.refresh_token)
        .await
        .expect("fresh session refresh challenge");
    let mut envelope = proof.envelope;
    envelope.command_id = Uuid::new_v4();
    let signature = key.wire_signature(&envelope);
    let mut sibling = binding.clone();
    sibling.conversation = Uuid::new_v4().to_string();
    let refresh = |binding| checklist_store_identity::RefreshFinish {
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        binding: Some(binding),
        signature: Signature::parse(&signature).expect("fixture signature"),
    };
    assert!(
        host_attestation::refresh(&fixture.service, &worker.refresh_token, refresh(sibling))
            .await
            .is_err()
    );
    let refreshed = host_attestation::refresh(
        &fixture.service,
        &worker.refresh_token,
        refresh(binding.clone()),
    )
    .await
    .expect("exact attested refresh after a scope refusal");
    assert_eq!(worker.issuer_id, refreshed.issuer_id);
}
