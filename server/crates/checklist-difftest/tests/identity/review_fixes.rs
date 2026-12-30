use super::fixtures::*;
use checklist_domain::identity::{
    Audience, EnrollmentPurpose, EnrollmentTarget, KeyPurpose, Permission, Signature, encode_secret,
};
use checklist_store_identity::{
    ApprovedEnrollment, Credentials, PairFinish, ReauthenticateFinish, RecoveryFinish,
    RefreshFinish,
};
use checklist_store_runtime::identity::fixture::credentials;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

const ADD_OWNER: &str = "POST /v1/auth/owner/enrollments";
const KEY_APPROVAL: &str = "POST /v1/auth/issuers/{id}/key-approvals";

#[checklist_test_pg::pg_test]
async fn store_only_fence_stops_recovery_waiting_for_exclusive_admission() {
    const ADMISSION_LOCK: i64 = 0x434c_4144_4d49_5401;
    let f = Fixture::new().await;
    let request = recovery_request(&f, "replacement-owner", &Key::new()).await;
    let challenge_id = request.challenge_id;
    let mut blocker = f.pool.begin().await.expect("shared admission blocker");
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await
        .expect("blocker backend");
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(ADMISSION_LOCK)
        .execute(&mut *blocker)
        .await
        .expect("hold shared admission");
    let mut recover = std::pin::pin!(credentials(&f.service).recover_owner(&f.operator, request));
    let wait = tokio::time::timeout(
        Duration::from_millis(400),
        wait_for_admission(&f.pool, blocker_pid),
    );
    tokio::select! {
        _ = &mut recover => panic!("recovery finished before taking exclusive admission"),
        () = async { wait.await.expect("recovery must queue for exclusive admission") } => {},
    }

    f.store.block_primary();
    blocker.rollback().await.expect("release shared admission");
    error_code(recover.await, "STORE_FENCED");
    let state: (i64, bool, i64) = sqlx::query_as(
        "SELECT authority_epoch::bigint, used_at IS NULL,
                (SELECT count(*) FROM checklist.identity_owner_recoveries)
         FROM checklist.installation CROSS JOIN checklist.auth_challenges WHERE id=$1",
    )
    .bind(challenge_id)
    .fetch_one(&f.pool)
    .await
    .expect("inspect the unchanged recovery state");
    assert_eq!(state, (1, true, 0));
}

async fn wait_for_admission(pool: &sqlx::PgPool, blocker_pid: i32) {
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_locks
             WHERE locktype='advisory' AND mode='ExclusiveLock' AND NOT granted
               AND $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(blocker_pid)
        .fetch_one(pool)
        .await
        .expect("observe the exclusive admission waiter");
        if waiting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn successor(key: &Key, issuer: &str, purpose: KeyPurpose, generation: &str) -> EnrollmentTarget {
    let mut target = key.target(issuer, purpose);
    target.generation = Some(generation.to_owned());
    target
}

async fn approve(
    f: &Fixture,
    target: EnrollmentTarget,
    purpose: EnrollmentPurpose,
    method: &str,
) -> ApprovedEnrollment {
    let args = json!({"purpose":purpose,"target":target,"machine":null});
    let signed = sign_command(f, method, None, &args).await;
    f.service
        .approve_enrollment(
            &f.owner.access_token,
            signed.mutation(),
            target,
            None,
            purpose,
        )
        .await
        .expect("signed approval")
        .1
        .expect("fresh code")
}

async fn prepare_pair(
    f: &Fixture,
    approval: &ApprovedEnrollment,
    key: &Key,
    audience: Audience,
) -> PairFinish {
    let mut envelope = f
        .service
        .pair_challenge(audience, pair_start(approval, key))
        .await
        .expect("pair challenge")
        .envelope;
    envelope.command_id = Uuid::new_v4();
    pair_finish(approval, key, &envelope)
}

#[checklist_test_pg::pg_test]
async fn signed_successor_generation_cannot_float_or_be_changed_after_signing() {
    let f = Fixture::new().await;
    let (_, machine) = f.machine(Permission::Read).await;
    let id = &machine.issuer_id;
    let purpose = EnrollmentPurpose::MachineKeyRotation;
    let key = Key::new();
    let stale = successor(&key, id, KeyPurpose::MachineAttestation, "2");
    let args = json!({"purpose":purpose,"target":stale,"machine":null});
    let signed = sign_command(&f, KEY_APPROVAL, None, &args).await;
    let pending = approve(&f, stale.clone(), purpose, KEY_APPROVAL).await;
    let pending_finish = prepare_pair(&f, &pending, &key, Audience::Machine).await;

    let next = Key::new();
    let next_target = successor(&next, id, KeyPurpose::MachineAttestation, "2");
    let next_approval = approve(&f, next_target, purpose, KEY_APPROVAL).await;
    let current = pair(&f.service, Audience::Machine, &next_approval, &next).await;
    assert_eq!(current.issuer_generation, "2");
    error_code(
        f.service
            .approve_enrollment(
                &f.owner.access_token,
                signed.mutation(),
                stale.clone(),
                None,
                purpose,
            )
            .await,
        "FORBIDDEN",
    );
    let changed = successor(&key, id, KeyPurpose::MachineAttestation, "3");
    error_code(
        f.service
            .approve_enrollment(
                &f.owner.access_token,
                signed.mutation(),
                changed,
                None,
                purpose,
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
    error_code(
        f.service
            .finish_pair(Audience::Machine, pending_finish)
            .await,
        "FORBIDDEN",
    );
    f.service
        .authenticate(&current.access_token, Audience::Machine)
        .await
        .expect("target authority remains on generation two");
}

#[checklist_test_pg::pg_test]
async fn revoked_approver_voids_pending_challenges_and_finishes_for_other_issuers() {
    let f = Fixture::new().await;
    let reviewer = Key::new();
    let reviewer_id = "surviving-owner";
    let approval = approve(
        &f,
        reviewer.target(reviewer_id, KeyPurpose::OwnerSigning),
        EnrollmentPurpose::AdditionalOwner,
        ADD_OWNER,
    )
    .await;
    let reviewer_credentials = pair(&f.service, Audience::Owner, &approval, &reviewer).await;

    let owner = Key::new();
    let owner_approval = approve(
        &f,
        owner.target("pending-owner", KeyPurpose::OwnerSigning),
        EnrollmentPurpose::AdditionalOwner,
        ADD_OWNER,
    )
    .await;
    let owner_finish = prepare_pair(&f, &owner_approval, &owner, Audience::Owner).await;
    let (_, machine) = f.machine(Permission::Read).await;
    let machine_key = Key::new();
    let machine_approval = approve(
        &f,
        successor(
            &machine_key,
            &machine.issuer_id,
            KeyPurpose::MachineAttestation,
            "2",
        ),
        EnrollmentPurpose::MachineKeyRotation,
        KEY_APPROVAL,
    )
    .await;
    let machine_finish = prepare_pair(&f, &machine_approval, &machine_key, Audience::Machine).await;
    let reauth = reauth_request(&f, OWNER_ID, &f.owner_key).await;

    revoke_original_approver(&f, &reviewer_credentials, &reviewer).await;
    assert_revoked_approver_pair_refusals(
        &f,
        [
            (Audience::Owner, owner_approval, owner, owner_finish),
            (
                Audience::Machine,
                machine_approval,
                machine_key,
                machine_finish,
            ),
        ],
    )
    .await;
    error_code(f.service.reauth_challenge(OWNER_ID).await, "FORBIDDEN");
    error_code(f.service.finish_reauth(reauth).await, "FORBIDDEN");
    f.service
        .authenticate(&machine.access_token, Audience::Machine)
        .await
        .expect("pending rotation did not replace the machine");
}

async fn revoke_original_approver(f: &Fixture, reviewer_credentials: &Credentials, reviewer: &Key) {
    let revoke = sign_command_as(
        &f.service,
        reviewer_credentials,
        reviewer,
        "POST /v1/auth/issuers/{id}/revoke",
        None,
        &json!({"issuer_id": OWNER_ID}),
    )
    .await;
    f.service
        .revoke_issuer(
            &reviewer_credentials.access_token,
            revoke.mutation(),
            OWNER_ID,
        )
        .await
        .expect("second owner revokes the original approver");
}

async fn assert_revoked_approver_pair_refusals(
    f: &Fixture,
    pairs: [(Audience, ApprovedEnrollment, Key, PairFinish); 2],
) {
    for (audience, approval, key, finish) in pairs {
        error_code(
            f.service
                .pair_challenge(audience, pair_start(&approval, &key))
                .await,
            "FORBIDDEN",
        );
        error_code(f.service.finish_pair(audience, finish).await, "FORBIDDEN");
    }
}

#[checklist_test_pg::pg_test]
async fn key_material_is_separated_and_transport_rotation_keeps_the_signing_key() {
    let f = Fixture::new().await;
    let (machine, _) = f.machine(Permission::Read).await;
    let purpose = EnrollmentPurpose::OwnerKeyRotation;
    assert_key_purposes_are_exclusive(&f, &machine, purpose).await;
    let current = rotate_transport_and_verify_signing(&f, purpose).await;
    let (current, revoked) = rotate_signing_key(&f, current, purpose).await;
    assert_historical_signing_key_cannot_pair_as_machine(&f, &current, &revoked).await;
}

async fn assert_key_purposes_are_exclusive(f: &Fixture, machine: &Key, purpose: EnrollmentPurpose) {
    for key in [&f.owner_key, &f.recovery_key, machine] {
        let target = successor(key, OWNER_ID, KeyPurpose::OwnerTransport, "2");
        let approval = approve(f, target, purpose, KEY_APPROVAL).await;
        let finish = prepare_pair(f, &approval, key, Audience::Owner).await;
        error_code(
            f.service.finish_pair(Audience::Owner, finish).await,
            "FORBIDDEN",
        );
    }
    let approval = f
        .machine_approval("offline-as-machine", &f.recovery_key, Permission::Read)
        .await;
    let finish = prepare_pair(f, &approval, &f.recovery_key, Audience::Machine).await;
    error_code(
        f.service.finish_pair(Audience::Machine, finish).await,
        "FORBIDDEN",
    );
    let approval = approve(
        f,
        f.recovery_key
            .target("offline-as-owner", KeyPurpose::OwnerSigning),
        EnrollmentPurpose::AdditionalOwner,
        ADD_OWNER,
    )
    .await;
    let finish = prepare_pair(f, &approval, &f.recovery_key, Audience::Owner).await;
    error_code(
        f.service.finish_pair(Audience::Owner, finish).await,
        "FORBIDDEN",
    );
    let recovery = recovery_request(f, "machine-as-owner", machine).await;
    error_code(
        credentials(&f.service)
            .recover_owner(&f.operator, recovery)
            .await,
        "FORBIDDEN",
    );
    f.service
        .authenticate(&f.owner.access_token, Audience::Owner)
        .await
        .expect("refused replacement leaves current authority live");
}

async fn rotate_transport_and_verify_signing(
    f: &Fixture,
    purpose: EnrollmentPurpose,
) -> Credentials {
    let reauth_from_old_generation = reauth_request(f, OWNER_ID, &f.owner_key).await;
    let pending_key = Key::new();
    let pending = approve(
        f,
        pending_key.target("pending-under-gen-one", KeyPurpose::OwnerSigning),
        EnrollmentPurpose::AdditionalOwner,
        ADD_OWNER,
    )
    .await;
    let transport = Key::new();
    let target = successor(&transport, OWNER_ID, KeyPurpose::OwnerTransport, "2");
    let approval = approve(f, target, purpose, KEY_APPROVAL).await;
    let current = pair(&f.service, Audience::Owner, &approval, &transport).await;
    assert_eq!(current.issuer_generation, "2");
    error_code(
        f.service
            .pair_challenge(Audience::Owner, pair_start(&pending, &pending_key))
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service.finish_reauth(reauth_from_old_generation).await,
        "FORBIDDEN",
    );
    let wrong_reauth = reauth_request(f, OWNER_ID, &transport).await;
    error_code(f.service.finish_reauth(wrong_reauth).await, "FORBIDDEN");
    let reauth = reauth_request(f, OWNER_ID, &f.owner_key).await;
    f.service
        .finish_reauth(reauth)
        .await
        .expect("signing key carries forward")
}

async fn rotate_signing_key(
    f: &Fixture,
    current: Credentials,
    purpose: EnrollmentPurpose,
) -> (Credentials, Key) {
    let revoked = Key::new();
    let target = successor(&revoked, OWNER_ID, KeyPurpose::OwnerSigning, "3");
    let args = json!({"purpose":purpose,"target":target,"machine":null});
    let signed = sign_command_as(
        &f.service,
        &current,
        &f.owner_key,
        KEY_APPROVAL,
        None,
        &args,
    )
    .await;
    let approval = f
        .service
        .approve_enrollment(
            &current.access_token,
            signed.mutation(),
            target,
            None,
            purpose,
        )
        .await
        .expect("approve a distinct signing key")
        .1
        .expect("pairing code");
    let current = pair(&f.service, Audience::Owner, &approval, &revoked).await;
    assert_eq!(current.issuer_generation, "3");
    (current, revoked)
}

async fn assert_historical_signing_key_cannot_pair_as_machine(
    f: &Fixture,
    current: &Credentials,
    revoked: &Key,
) {
    let purpose = EnrollmentPurpose::MachineEnroll;
    let target = f.owner_key.target(
        "historical-signing-as-machine",
        KeyPurpose::MachineAttestation,
    );
    let scopes = machine_approval(Permission::Read);
    let args = json!({"purpose":purpose,"target":target,"machine":scopes});
    let signed = sign_command_as(
        &f.service,
        current,
        revoked,
        "POST /v1/auth/machines/enrollments",
        None,
        &args,
    )
    .await;
    let approval = f
        .service
        .approve_enrollment(
            &current.access_token,
            signed.mutation(),
            target,
            Some(scopes),
            purpose,
        )
        .await
        .expect("approve machine target")
        .1
        .expect("pairing code");
    let finish = prepare_pair(f, &approval, &f.owner_key, Audience::Machine).await;
    error_code(
        f.service.finish_pair(Audience::Machine, finish).await,
        "FORBIDDEN",
    );
}

#[checklist_test_pg::pg_test]
async fn concurrent_registration_cannot_assign_one_key_to_two_purposes() {
    let f = Fixture::new().await;
    let key = Key::new();
    let owner = approve(
        &f,
        key.target("concurrent-owner", KeyPurpose::OwnerSigning),
        EnrollmentPurpose::AdditionalOwner,
        ADD_OWNER,
    )
    .await;
    let machine = f
        .machine_approval("concurrent-machine", &key, Permission::Read)
        .await;
    let owner_finish = prepare_pair(&f, &owner, &key, Audience::Owner).await;
    let machine_finish = prepare_pair(&f, &machine, &key, Audience::Machine).await;
    let (owner, machine) = tokio::join!(
        f.service.finish_pair(Audience::Owner, owner_finish),
        f.service.finish_pair(Audience::Machine, machine_finish),
    );
    let refusal = match (owner, machine) {
        (Ok(_), Err(refusal)) | (Err(refusal), Ok(_)) => refusal,
        _ => panic!("exactly one key purpose must register"),
    };
    assert_eq!(refusal.code(), "FORBIDDEN");
}

#[checklist_test_pg::pg_test]
async fn reauthentication_replaces_a_lost_family_without_reviving_spent_refresh() {
    let f = Fixture::new().await;
    let old = &f.owner.refresh_token;
    let mut refresh = f
        .service
        .refresh_challenge(old)
        .await
        .expect("refresh challenge")
        .envelope;
    refresh.command_id = Uuid::new_v4();
    let lost = f
        .service
        .finish_refresh(
            old,
            RefreshFinish {
                challenge_id: refresh.challenge_id,
                command_id: refresh.command_id,
                signature: f.owner_key.sign(&refresh),
                binding: None,
            },
        )
        .await
        .expect("simulate losing the completed refresh response");
    let proof = reauth_request(&f, OWNER_ID, &f.owner_key).await;
    let replay = ReauthenticateFinish {
        issuer_id: proof.issuer_id.clone(),
        challenge_id: proof.challenge_id,
        command_id: proof.command_id,
        signature: Signature::parse(&encode_secret(proof.signature.as_bytes()))
            .expect("exact replay signature"),
    };
    let replacement = f
        .service
        .finish_reauth(proof)
        .await
        .expect("recover with owner presence");
    assert_eq!(replacement.issuer_id, f.owner.issuer_id);
    assert_eq!(replacement.issuer_generation, f.owner.issuer_generation);
    for access in [&f.owner.access_token, &lost.access_token] {
        assert!(
            f.service
                .authenticate(access, Audience::Owner)
                .await
                .is_err()
        );
    }
    for refresh in [old, &lost.refresh_token] {
        assert!(f.service.refresh_challenge(refresh).await.is_err());
    }
    error_code(f.service.finish_reauth(replay).await, "FORBIDDEN");
    f.service
        .authenticate(&replacement.access_token, Audience::Owner)
        .await
        .expect("old credentials did not fence the new family");
    f.service
        .refresh_challenge(&replacement.refresh_token)
        .await
        .expect("replacement family can refresh");
}

async fn reauth_request(f: &Fixture, issuer: &str, key: &Key) -> ReauthenticateFinish {
    let mut proof = f
        .service
        .reauth_challenge(issuer)
        .await
        .expect("owner reauth challenge")
        .envelope;
    proof.command_id = Uuid::new_v4();
    ReauthenticateFinish {
        issuer_id: issuer.to_owned(),
        challenge_id: proof.challenge_id,
        command_id: proof.command_id,
        signature: key.sign(&proof),
    }
}

async fn recovery_request(f: &Fixture, issuer: &str, key: &Key) -> RecoveryFinish {
    let target = key.target(issuer, KeyPurpose::OwnerSigning);
    let mut proof = credentials(&f.service)
        .recovery_challenge(&f.operator, &target)
        .await
        .expect("offline recovery challenge")
        .envelope;
    proof.command_id = Uuid::new_v4();
    RecoveryFinish {
        target,
        replacement_key: key.public(),
        challenge_id: proof.challenge_id,
        command_id: proof.command_id,
        replacement_signature: key.sign(&proof),
        recovery_signature: f.recovery_key.sign(&proof),
    }
}
