use super::fixtures::*;
use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose, Permission};
use checklist_store::{
    Error,
    base::Identity,
    identity::{
        AgentAction, AgentEnroll, CommandFuture, RecoveryFinish, RefreshFinish, VerifiedOwner,
    },
};
use serde_json::json;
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
    error_code(
        f.service
            .pair_challenge(Audience::Machine, pair_start(&approval, &wrong_key))
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .pair_challenge(Audience::Owner, pair_start(&approval, &machine_key))
            .await,
        "FORBIDDEN",
    );
    let a = f
        .service
        .pair_challenge(Audience::Machine, pair_start(&approval, &machine_key))
        .await
        .expect("first challenge");
    assert_eq!(a.approval_id, Some(approval.approval_id));
    assert_eq!(a.envelope.purpose, "machine_pair");
    assert_eq!(a.envelope.issuer_generation, "1");
    let b = f
        .service
        .pair_challenge(Audience::Machine, pair_start(&approval, &machine_key))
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
            .finish_pair(Audience::Machine, pair_finish(&approval, &wrong_key, &a))
            .await,
        "FORBIDDEN",
    );
    let mut mismatched = pair_finish(&approval, &machine_key, &a);
    mismatched.signature = wrong_key.sign(&a);
    error_code(
        f.service.finish_pair(Audience::Machine, mismatched).await,
        "FORBIDDEN",
    );

    let (left, right) = tokio::join!(
        f.service
            .finish_pair(Audience::Machine, pair_finish(&approval, &machine_key, &a)),
        f.service
            .finish_pair(Audience::Machine, pair_finish(&approval, &machine_key, &b)),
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
    let second = Key::new();
    let purpose = EnrollmentPurpose::AdditionalOwner;
    let target = second.target("second-owner", KeyPurpose::OwnerSigning);
    let args = json!({"purpose":purpose, "target":target, "machine":null});
    let signed = sign_command(&f, "POST /v1/auth/owner/enrollments", None, &args).await;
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

    let successor = Key::new();
    let purpose = EnrollmentPurpose::OwnerKeyRotation;
    let mut target = successor.target(OWNER_ID, KeyPurpose::OwnerSigning);
    target.generation = Some("2".to_owned());
    let args = json!({"purpose":purpose, "target":target, "machine":null});
    let signed = sign_command(&f, "POST /v1/auth/issuers/{id}/key-approvals", None, &args).await;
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
    let rotated = f
        .service
        .finish_pair(
            Audience::Owner,
            pair_finish(&approval, &successor, &envelope),
        )
        .await
        .expect("successor proves its own key");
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
        f.service
            .recovery_challenge(&foreign_operator, &target)
            .await,
        "FORBIDDEN",
    );
    let mut envelope = f
        .service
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
        f.service
            .recover_owner(&f.operator, finish(&f.owner_key, &replacement))
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .recover_owner(&f.operator, finish(&f.recovery_key, &f.owner_key))
            .await,
        "FORBIDDEN",
    );
    let recovered = f
        .service
        .recover_owner(&f.operator, finish(&f.recovery_key, &replacement))
        .await
        .expect("operator and both offline and replacement signatures");
    assert_eq!(recovered.issuer_id, target.issuer_id);
    error_code(
        f.service
            .recover_owner(&f.operator, finish(&f.recovery_key, &replacement))
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .pair_challenge(Audience::Machine, pair_start(&stale_approval, &stale_key))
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
    let challenge = f
        .service
        .agent_challenge(&machine.access_token, &binding)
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
            .finish_refresh(&enrolled.refresh_token, refresh(&key, changed))
            .await,
        "FORBIDDEN",
    );
    let rotated = f
        .service
        .finish_refresh(&enrolled.refresh_token, refresh(&key, binding.clone()))
        .await
        .expect("trusted refresh proof");
    assert_eq!(rotated.issuer_id, enrolled.issuer_id);
    assert_eq!(rotated.issuer_generation, enrolled.issuer_generation);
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

    let resumed = f.agent(&key, &machine, &binding).await;
    assert_eq!(resumed.issuer_id, enrolled.issuer_id);
    assert_eq!(resumed.issuer_generation, "2");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.native_conversations")
        .fetch_one(&f.pool)
        .await
        .expect("canonical session count");
    assert_eq!(count, 1);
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
    let method = "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke";
    let args = json!({"project_id":PROJECT,"issuer_id":agent.issuer_id});
    let signed = sign_command(&f, method, Some(PROJECT), &args).await;
    f.service
        .revoke_grant(
            &f.owner.access_token,
            signed.mutation(),
            PROJECT,
            &agent.issuer_id,
        )
        .await
        .expect("signed grant revocation");
    error_code(
        f.service
            .with_agent_authority(&agent.access_token, PROJECT, READ, read)
            .await,
        "FORBIDDEN",
    );
}

#[tokio::test]
async fn agent_machine_and_replay_cannot_create_owner_origin() {
    let f = Fixture::new().await;
    let (host_key, machine) = f.machine(Permission::Write).await;
    let agent = f.agent(&host_key, &machine, &native_binding()).await;
    let baseline = f.count_owner_proofs().await;
    let payload = json!({"request_id":"request","form_revision":"1","answer":"fixture"});
    let stale_grant = sign_command(&f, ANSWER, Some(PROJECT), &payload).await;
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2",
    ).bind(PROJECT).bind(OWNER_ID).execute(&f.pool).await.expect("advance synthetic project grant");
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                stale_grant.command(ANSWER, Some(PROJECT), &payload),
                write_owner_response,
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
    let signed = sign_command(&f, ANSWER, Some(PROJECT), &payload).await;
    for token in [&agent.access_token, &machine.access_token] {
        error_code(
            f.service
                .submit_owner(
                    token,
                    signed.command(ANSWER, Some(PROJECT), &payload),
                    write_owner_response,
                )
                .await,
            "FORBIDDEN",
        );
    }
    let mut missing_admission = signed.command(ANSWER, Some(PROJECT), &payload);
    missing_admission.admission = None;
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                missing_admission,
                write_owner_response,
            )
            .await,
        "COMMAND_ADMISSION_REQUIRED",
    );
    let forged = json!({"request_id":"request","origin":"human_ui"});
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                signed.command(ANSWER, Some(PROJECT), &forged),
                write_owner_response,
            )
            .await,
        "INVALID_INPUT",
    );
    let changed = json!({"request_id":"request","form_revision":"2","answer":"fixture"});
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                signed.command(ANSWER, Some(PROJECT), &changed),
                write_owner_response,
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                signed.command(ANSWER, Some(OTHER_PROJECT), &payload),
                write_owner_response,
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
    assert_eq!(f.count_owner_proofs().await, baseline);
    assert_eq!(f.count_responses().await, 0);
    let original = f
        .service
        .submit_owner(
            &f.owner.access_token,
            signed.command(ANSWER, Some(PROJECT), &payload),
            write_owner_response,
        )
        .await
        .expect("one signed owner admission");
    let replay = f
        .service
        .submit_owner(
            &f.owner.access_token,
            signed.command(ANSWER, Some(PROJECT), &payload),
            |_, _| Box::pin(async { panic!("a replay cannot execute") }),
        )
        .await
        .expect("same retained result");
    assert_eq!(original, replay);
    let read = f
        .service
        .owner_receipt(&f.owner.access_token, Some(PROJECT), &original.command_id)
        .await
        .expect("recover retained reply");
    assert_eq!(original, read);
    let fresh = f
        .service
        .owner_challenge(
            &f.owner.access_token,
            ANSWER,
            Some(PROJECT),
            original.command_id.parse().expect("original command ID"),
            command_digest(ANSWER, Some(PROJECT), &payload),
        )
        .await
        .expect("new challenge for exact retained command");
    let headers = checklist_store::identity::OwnerHeaders {
        device_id: f.owner.issuer_id.clone(),
        challenge_id: fresh.envelope.challenge_id,
        signature: f.owner_key.sign(&fresh.envelope),
    };
    let mut same_intent = signed.command(ANSWER, Some(PROJECT), &payload);
    same_intent.signature = Some(&headers);
    same_intent.admission = None;
    let fresh_replay = f
        .service
        .submit_owner(&f.owner.access_token, same_intent, |_, _| {
            Box::pin(async { panic!("a fresh signature cannot run an exact terminal replay") })
        })
        .await
        .expect("fresh signature can recover the same receipt");
    assert_eq!(original, fresh_replay);
    let new_id = f
        .service
        .mint(&f.owner.access_token, Audience::Owner)
        .await
        .expect("new ID");
    let new_id_text = new_id.command_id.to_string();
    let mut replay = signed.command(ANSWER, Some(PROJECT), &payload);
    replay.command_id = &new_id_text;
    replay.admission = Some(new_id.proof());
    error_code(
        f.service
            .submit_owner(&f.owner.access_token, replay, write_owner_response)
            .await,
        "OWNER_PROOF_REFUSED",
    );
    assert_eq!(f.count_owner_proofs().await, baseline + 1);
    assert_eq!(f.count_responses().await, 1);
}

fn write_owner_response(db: &mut PgConnection, proof: VerifiedOwner) -> CommandFuture<'_> {
    Box::pin(async move {
        sqlx::query(
            "INSERT INTO checklist.request_responses
            (project_id,id,request_id,revision,form_revision,origin,proof_id,created_at,payload)
         VALUES ($1,$2,'request',1,1,'owner_verified',$3,clock_timestamp(),'{}')",
        )
        .bind(PROJECT)
        .bind(Uuid::new_v4().to_string())
        .bind(proof.proof_id())
        .execute(db)
        .await?;
        Ok(terminal())
    })
}
