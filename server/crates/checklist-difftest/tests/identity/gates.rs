use super::fixtures::*;
use checklist_domain::identity::{
    Audience, BrokerBinding, EnrollmentPurpose, Envelope, FULL_AGENT_CAPABILITY, KeyPurpose,
    Permission,
};
use checklist_store_admission::Receipt;
use checklist_store_core::{Error, Identity};
use checklist_store_identity::owner::{CommandFuture, VerifiedOwner};
use checklist_store_identity::{ApprovedEnrollment, Credentials, RecoveryFinish, RefreshFinish};
use checklist_store_identity_service::assembly::AgentAction;
use checklist_store_runtime::identity::AgentEnroll;
use checklist_store_runtime::identity::fixture::credentials;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const ANSWER: &str = "human_request_answer";
const READ: AgentAction = AgentAction {
    method: "project_settings",
    capability: "settings_read",
    role: "worker",
    permission: Permission::Read,
};
const WRITE: AgentAction = AgentAction {
    method: "project_settings_save",
    capability: "settings_write",
    role: "worker",
    permission: Permission::Write,
};

#[tokio::test]
async fn machine_pair_denies_copied_code_and_allows_one_concurrent_finish() {
    let f = Fixture::new().await;
    let machine_key = Key::new();
    let wrong_key = Key::new();
    let approval = f
        .machine_approval(MACHINE_ID, &machine_key, Permission::Write)
        .await;
    let (a, b) = machine_pair_challenges(&f, &approval, &machine_key, &wrong_key).await;
    finish_concurrent_machine_pair(&f, &approval, &machine_key, &a, &b).await;
}

async fn machine_pair_challenges(
    f: &Fixture,
    approval: &ApprovedEnrollment,
    machine_key: &Key,
    wrong_key: &Key,
) -> (Envelope, Envelope) {
    error_code(
        f.service
            .pair_challenge(Audience::Machine, pair_start(approval, wrong_key))
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .pair_challenge(Audience::Owner, pair_start(approval, machine_key))
            .await,
        "FORBIDDEN",
    );
    let a = f
        .service
        .pair_challenge(Audience::Machine, pair_start(approval, machine_key))
        .await
        .expect("first challenge");
    assert_eq!(a.approval_id, Some(approval.approval_id));
    assert_eq!(a.envelope.purpose, "machine_pair");
    assert_eq!(a.envelope.issuer_generation, "1");
    let b = f
        .service
        .pair_challenge(Audience::Machine, pair_start(approval, machine_key))
        .await
        .expect("second challenge");
    let before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.auth_tokens WHERE issuer_id=$1")
            .bind(MACHINE_ID)
            .fetch_one(&f.pool)
            .await
            .expect("token count");
    assert_eq!(before, 0, "challenge must issue no token");
    let mut a = a.envelope;
    let mut b = b.envelope;
    a.command_id = Uuid::new_v4();
    b.command_id = Uuid::new_v4();
    error_code(
        f.service
            .finish_pair(Audience::Machine, pair_finish(approval, wrong_key, &a))
            .await,
        "FORBIDDEN",
    );
    let mut mismatched = pair_finish(approval, machine_key, &a);
    mismatched.signature = wrong_key.sign(&a);
    error_code(
        f.service.finish_pair(Audience::Machine, mismatched).await,
        "FORBIDDEN",
    );
    (a, b)
}

async fn finish_concurrent_machine_pair(
    f: &Fixture,
    approval: &ApprovedEnrollment,
    machine_key: &Key,
    a: &Envelope,
    b: &Envelope,
) {
    let (left, right) = tokio::join!(
        f.service
            .finish_pair(Audience::Machine, pair_finish(approval, machine_key, a)),
        f.service
            .finish_pair(Audience::Machine, pair_finish(approval, machine_key, b)),
    );
    let credentials = match (left, right) {
        (Ok(credentials), Err(Error::Unauthorized))
        | (Err(Error::Unauthorized), Ok(credentials)) => credentials,
        _ => panic!("exactly one of two valid finishes must activate"),
    };
    f.service
        .authenticate(&credentials.access_token, Audience::Machine)
        .await
        .expect("machine-only bearer");
    error_code(
        f.service
            .authenticate(&credentials.access_token, Audience::Owner)
            .await,
        "FORBIDDEN",
    );
    let after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.auth_tokens WHERE issuer_id=$1")
            .bind(MACHINE_ID)
            .fetch_one(&f.pool)
            .await
            .expect("token count");
    assert_eq!(after, 2);
}

#[tokio::test]
async fn additional_owner_and_signing_successor_are_key_bound() {
    let f = Fixture::new().await;
    let second_owner = enroll_additional_owner(&f).await;
    let rotated = rotate_owner_signing_key(&f).await;
    assert_owner_rotation(&f, &rotated, &second_owner).await;
}

async fn enroll_additional_owner(f: &Fixture) -> Credentials {
    let second = Key::new();
    let purpose = EnrollmentPurpose::AdditionalOwner;
    let target = second.target("second-owner", KeyPurpose::OwnerSigning);
    let args = json!({"purpose":purpose, "target":target, "machine":null});
    let signed = sign_command(f, "POST /v1/auth/owner/enrollments", None, &args).await;
    let (_, approval) = f
        .service
        .approve_enrollment(
            &f.owner.access_token,
            signed.mutation(),
            target.clone(),
            None,
            purpose,
        )
        .await
        .expect("additional device approval");
    let second_owner = pair(
        &f.service,
        Audience::Owner,
        &approval.expect("approval code"),
        &second,
    )
    .await;
    assert_eq!(second_owner.issuer_id, "second-owner");
    let (_, replay) = f
        .service
        .approve_enrollment(
            &f.owner.access_token,
            signed.mutation(),
            target,
            None,
            purpose,
        )
        .await
        .expect("retained enrollment receipt");
    assert!(
        replay.is_none(),
        "a receipt must not replay the one-use code"
    );
    second_owner
}

async fn rotate_owner_signing_key(f: &Fixture) -> Credentials {
    let successor = Key::new();
    let purpose = EnrollmentPurpose::OwnerKeyRotation;
    let mut target = successor.target(OWNER_ID, KeyPurpose::OwnerSigning);
    target.generation = Some("2".to_owned());
    let args = json!({"purpose":purpose, "target":target, "machine":null});
    let signed = sign_command(f, "POST /v1/auth/issuers/{id}/key-approvals", None, &args).await;
    let (_, approval) = f
        .service
        .approve_enrollment(
            &f.owner.access_token,
            signed.mutation(),
            target,
            None,
            purpose,
        )
        .await
        .expect("successor fingerprint approved");
    let approval = approval.expect("successor pairing code");
    let mut envelope = f
        .service
        .pair_challenge(Audience::Owner, pair_start(&approval, &successor))
        .await
        .expect("successor challenge")
        .envelope;
    assert_eq!(envelope.issuer_generation, "2");
    envelope.command_id = Uuid::new_v4();
    let mut bad_finish = pair_finish(&approval, &successor, &envelope);
    bad_finish.signature = f.owner_key.sign(&envelope);
    error_code(
        f.service.finish_pair(Audience::Owner, bad_finish).await,
        "FORBIDDEN",
    );
    f.service
        .authenticate(&f.owner.access_token, Audience::Owner)
        .await
        .expect("current owner until proof");
    f.service
        .finish_pair(
            Audience::Owner,
            pair_finish(&approval, &successor, &envelope),
        )
        .await
        .expect("successor proves its own key")
}

async fn assert_owner_rotation(f: &Fixture, rotated: &Credentials, second_owner: &Credentials) {
    assert_eq!(rotated.issuer_generation, "2");
    error_code(
        f.service
            .authenticate(&f.owner.access_token, Audience::Owner)
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service.refresh_challenge(&f.owner.refresh_token).await,
        "FORBIDDEN",
    );
    f.service
        .authenticate(&rotated.access_token, Audience::Owner)
        .await
        .expect("rotated owner bearer");
    f.service
        .authenticate(&second_owner.access_token, Audience::Owner)
        .await
        .expect("independent owner still live");
}

#[tokio::test]
async fn recovery_requires_operator_and_offline_proof_and_retires_old_epoch() {
    let f = Fixture::new().await;
    let stale_key = Key::new();
    let stale_approval = f
        .machine_approval(MACHINE_ID, &stale_key, Permission::Write)
        .await;
    let stale_signed = sign_command(
        &f,
        ANSWER,
        Some(PROJECT),
        &json!({"request_id":"request","answer":"fixture"}),
    )
    .await;
    let recovered = recover_with_offline_proof(&f).await;
    assert_old_owner_epoch_retired(&f, &recovered, &stale_approval, &stale_key, &stale_signed)
        .await;
}

async fn recover_with_offline_proof(f: &Fixture) -> Credentials {
    let replacement = Key::new();
    let target = replacement.target("recovered-owner", KeyPurpose::OwnerSigning);
    let (_, foreign_operator) = service(
        &f.pool,
        Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        },
    );
    error_code(
        credentials(&f.service)
            .recovery_challenge(&foreign_operator, &target)
            .await,
        "FORBIDDEN",
    );
    let mut envelope = credentials(&f.service)
        .recovery_challenge(&f.operator, &target)
        .await
        .expect("offline recovery challenge")
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let finish = |recovery: &Key, successor: &Key| RecoveryFinish {
        target: target.clone(),
        replacement_key: replacement.public(),
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        recovery_signature: recovery.sign(&envelope),
        replacement_signature: successor.sign(&envelope),
    };
    error_code(
        credentials(&f.service)
            .recover_owner(&f.operator, finish(&f.owner_key, &replacement))
            .await,
        "FORBIDDEN",
    );
    error_code(
        credentials(&f.service)
            .recover_owner(&f.operator, finish(&f.recovery_key, &f.owner_key))
            .await,
        "FORBIDDEN",
    );
    let recovered = credentials(&f.service)
        .recover_owner(&f.operator, finish(&f.recovery_key, &replacement))
        .await
        .expect("operator and both offline and replacement signatures");
    assert_eq!(recovered.issuer_id, target.issuer_id);
    error_code(
        credentials(&f.service)
            .recover_owner(&f.operator, finish(&f.recovery_key, &replacement))
            .await,
        "FORBIDDEN",
    );
    recovered
}

async fn assert_old_owner_epoch_retired(
    f: &Fixture,
    recovered: &Credentials,
    stale_approval: &ApprovedEnrollment,
    stale_key: &Key,
    stale_signed: &Signed,
) {
    error_code(
        f.service
            .pair_challenge(Audience::Machine, pair_start(stale_approval, stale_key))
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .submit_owner(
                &recovered.access_token,
                stale_signed.command(
                    ANSWER,
                    Some(PROJECT),
                    &json!({"request_id":"request","answer":"fixture"}),
                ),
                write_owner_response,
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
    error_code(
        f.service
            .authenticate(&f.owner.access_token, Audience::Owner)
            .await,
        "FORBIDDEN",
    );
    f.service
        .authenticate(&recovered.access_token, Audience::Owner)
        .await
        .expect("replacement authority");
    assert_eq!(f.count_responses().await, 0);
    let epoch: i64 =
        sqlx::query_scalar("SELECT authority_epoch::bigint FROM checklist.installation")
            .fetch_one(&f.pool)
            .await
            .expect("read synthetic authority epoch");
    assert_eq!(epoch, 2);
}

#[tokio::test]
async fn stale_primary_fences_reads_pairing_and_owner_mutations() {
    let f = Fixture::new().await;
    let machine = Key::new();
    let approved = f
        .machine_approval(MACHINE_ID, &machine, Permission::Write)
        .await;
    let current_server: Uuid = sqlx::query_scalar("SELECT server_id FROM checklist.installation")
        .fetch_one(&f.pool)
        .await
        .expect("synthetic server identity");
    let (stale_service, _) = service(
        &f.pool,
        Identity {
            server_id: current_server,
            incarnation: Uuid::new_v4(),
        },
    );
    error_code(
        stale_service
            .authenticate(&f.owner.access_token, Audience::Owner)
            .await,
        "STORE_CONTINUITY_UNPROVED",
    );
    error_code(
        stale_service
            .pair_challenge(Audience::Machine, pair_start(&approved, &machine))
            .await,
        "STORE_FENCED",
    );
    let payload = json!({"request_id":"request","answer":"fixture"});
    let signed = sign_command(&f, ANSWER, Some(PROJECT), &payload).await;
    f.service.block_primary();
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                signed.command(ANSWER, Some(PROJECT), &payload),
                write_owner_response,
            )
            .await,
        "STORE_FENCED",
    );
    assert_eq!(f.count_responses().await, 0);
}

#[tokio::test]
async fn trusted_broker_enrollment_and_refresh_preserve_exact_session() {
    let f = Fixture::new().await;
    let (key, machine) = f.machine(Permission::Write).await;
    let binding = native_binding();
    let (enrolled, changed) = enroll_only_exact_session(&f, &key, &machine, &binding).await;
    let rotated = refresh_only_exact_session(&f, &key, &enrolled, &binding, changed).await;
    assert_refresh_retires_bearers(&f, &enrolled, &rotated).await;
    let resumed = f.agent(&key, &machine, &binding).await;
    assert_eq!(resumed.issuer_id, enrolled.issuer_id);
    assert_eq!(resumed.issuer_generation, "2");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.native_conversations")
        .fetch_one(&f.pool)
        .await
        .expect("canonical session count");
    assert_eq!(count, 1);
}

async fn enroll_only_exact_session(
    f: &Fixture,
    key: &Key,
    machine: &Credentials,
    binding: &BrokerBinding,
) -> (Credentials, BrokerBinding) {
    let challenge = f
        .service
        .agent_challenge(&machine.access_token, binding)
        .await
        .expect("broker challenge");
    let mut changed = binding.clone();
    changed.conversation = "different-conversation".to_owned();
    let mut envelope = challenge.envelope;
    envelope.command_id = Uuid::new_v4();
    let finish = |binding| AgentEnroll {
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        binding,
        signature: key.sign(&envelope),
    };
    error_code(
        f.service
            .enroll_agent(&machine.access_token, finish(changed.clone()))
            .await,
        "FORBIDDEN",
    );
    let enrolled = f
        .service
        .enroll_agent(&machine.access_token, finish(binding.clone()))
        .await
        .expect("verified exact attestation");
    error_code(
        f.service
            .enroll_agent(&machine.access_token, finish(binding.clone()))
            .await,
        "FORBIDDEN",
    );
    (enrolled, changed)
}

async fn refresh_only_exact_session(
    f: &Fixture,
    key: &Key,
    enrolled: &Credentials,
    binding: &BrokerBinding,
    changed: BrokerBinding,
) -> Credentials {
    let mut envelope = f
        .service
        .refresh_challenge(&enrolled.refresh_token)
        .await
        .expect("agent refresh challenge")
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let refresh = |key: &Key, binding| RefreshFinish {
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        signature: key.sign(&envelope),
        binding: Some(binding),
    };
    error_code(
        f.service
            .finish_refresh(
                &enrolled.refresh_token,
                refresh(&f.owner_key, binding.clone()),
            )
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .finish_refresh(&enrolled.refresh_token, refresh(key, changed))
            .await,
        "FORBIDDEN",
    );
    let rotated = f
        .service
        .finish_refresh(&enrolled.refresh_token, refresh(key, binding.clone()))
        .await
        .expect("trusted refresh proof");
    assert_eq!(rotated.issuer_id, enrolled.issuer_id);
    assert_eq!(rotated.issuer_generation, enrolled.issuer_generation);
    rotated
}

async fn assert_refresh_retires_bearers(
    f: &Fixture,
    enrolled: &Credentials,
    rotated: &Credentials,
) {
    error_code(
        f.service
            .authenticate(&enrolled.access_token, Audience::Agent)
            .await,
        "FORBIDDEN",
    );
    f.service
        .authenticate(&rotated.access_token, Audience::Agent)
        .await
        .expect("rotated access");
    error_code(
        f.service.refresh_challenge(&enrolled.refresh_token).await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .authenticate(&rotated.access_token, Audience::Agent)
            .await,
        "FORBIDDEN",
    );
}

#[tokio::test]
async fn grants_intersect_workspace_machine_session_project_and_role() {
    let f = Fixture::new().await;
    let (key, machine) = f.machine(Permission::Read).await;
    let binding = native_binding();
    let mut changed = binding.clone();
    changed.provider = "claude".to_owned();
    error_code(
        f.service
            .agent_challenge(&machine.access_token, &changed)
            .await,
        "FORBIDDEN",
    );
    changed = binding.clone();
    changed.root_ref = "other-root".to_owned();
    error_code(
        f.service
            .agent_challenge(&machine.access_token, &changed)
            .await,
        "FORBIDDEN",
    );
    let agent = f.agent(&key, &machine, &binding).await;
    assert_agent_read_authority(&f, &agent).await;
    assert_agent_grant_revocation(&f, &agent).await;
}

async fn assert_agent_read_authority(f: &Fixture, agent: &Credentials) {
    let read = async |_: &mut PgConnection| Ok(3);
    assert_eq!(
        f.service
            .with_agent_authority(&agent.access_token, PROJECT, READ, read)
            .await
            .expect("allowed read"),
        3
    );
    error_code(
        f.service
            .with_agent_authority(&agent.access_token, OTHER_PROJECT, READ, read)
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .with_agent_authority(&agent.access_token, PROJECT, WRITE, read)
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .with_agent_authority(
                &agent.access_token,
                PROJECT,
                AgentAction {
                    role: "reviewer",
                    ..READ
                },
                read,
            )
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .with_agent_authority(
                &agent.access_token,
                PROJECT,
                AgentAction {
                    capability: ANSWER,
                    ..READ
                },
                read,
            )
            .await,
        "FORBIDDEN",
    );
}

async fn assert_agent_grant_revocation(f: &Fixture, agent: &Credentials) {
    let method = "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke";
    let args = json!({"project_id":PROJECT,"issuer_id":agent.issuer_id});
    let signed = sign_command(f, method, Some(PROJECT), &args).await;
    f.service
        .revoke_grant(
            &f.owner.access_token,
            signed.mutation(),
            PROJECT,
            &agent.issuer_id,
        )
        .await
        .expect("signed grant revocation");
    let read = async |_: &mut PgConnection| Ok(3);
    error_code(
        f.service
            .with_agent_authority(&agent.access_token, PROJECT, READ, read)
            .await,
        "FORBIDDEN",
    );
}

#[tokio::test]
async fn full_native_grant_reenrollment_preserves_narrowing_and_revocation() {
    let f = Fixture::new().await;
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    let machine = f.enroll_approved_machine(MACHINE_ID, &key, approval).await;
    let mut binding = native_binding();
    binding.capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    let initial = f.agent(&key, &machine, &binding).await;
    let write = async |_: &mut PgConnection| Ok(());
    assert!(
        f.service
            .with_agent_authority(&initial.access_token, PROJECT, WRITE, write)
            .await
            .is_ok()
    );
    binding.capabilities = [READ.capability.to_owned()].into();
    f.agent(&key, &machine, &binding).await;
    binding.capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    let resumed = f.agent(&key, &machine, &binding).await;
    assert_eq!(resumed.issuer_id, initial.issuer_id);
    assert_eq!(resumed.issuer_generation, "3");
    assert_agent_read_authority(&f, &resumed).await;
    assert_agent_grant_revocation(&f, &resumed).await;

    let mut envelope = f
        .service
        .agent_challenge(&machine.access_token, &binding)
        .await
        .expect("machine and workspace still authorized")
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let request = AgentEnroll {
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        binding,
        signature: key.sign(&envelope),
    };
    error_code(
        f.service.enroll_agent(&machine.access_token, request).await,
        "FORBIDDEN",
    );
}

include!("owner_origin.rs");
