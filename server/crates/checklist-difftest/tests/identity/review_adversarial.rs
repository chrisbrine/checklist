use super::fixtures::*;
use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose};
use checklist_store_identity::{PairFinish, RecoveryFinish, RefreshFinish};
use checklist_store_runtime::identity::fixture::credentials;
use serde_json::json;
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn review_expired_owner_challenge_cannot_admit_a_write() {
    let fixture = Fixture::new().await;
    let method = "human_request_answer";
    let args = json!({"request_id":"request","answer":"synthetic"});
    let signed = sign_command(&fixture, method, Some(PROJECT), &args).await;
    let changed = sqlx::query(
        "UPDATE checklist.auth_challenges SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(signed.headers.challenge_id)
    .execute(&fixture.pool)
    .await
    .expect("age the synthetic challenge");
    assert_eq!(changed.rows_affected(), 1);
    error_code(
        fixture
            .service
            .submit_owner(
                &fixture.owner.access_token,
                signed.command(method, Some(PROJECT), &args),
                |_, _| panic!("expired authority reached the write callback"),
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
    assert_eq!(fixture.count_owner_proofs().await, 0);
    assert_eq!(fixture.count_responses().await, 0);
}

#[checklist_test_pg::pg_test]
async fn review_concurrent_valid_refreshes_fence_the_winning_family() {
    let fixture = Fixture::new().await;
    let service = &fixture.service;
    let refresh = &fixture.owner.refresh_token;
    let make_request = |mut envelope: checklist_domain::identity::Envelope| {
        envelope.command_id = Uuid::new_v4();
        RefreshFinish {
            challenge_id: envelope.challenge_id,
            command_id: envelope.command_id,
            signature: fixture.owner_key.sign(&envelope),
            binding: None,
        }
    };
    let first = make_request(
        service
            .refresh_challenge(refresh)
            .await
            .expect("first challenge")
            .envelope,
    );
    let second = make_request(
        service
            .refresh_challenge(refresh)
            .await
            .expect("second challenge")
            .envelope,
    );
    let (left, right) = tokio::join!(
        service.finish_refresh(refresh, first),
        service.finish_refresh(refresh, second)
    );
    let (winner, loser) = match (left, right) {
        (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
        _ => panic!("exactly one rotation must return credentials"),
    };
    assert_eq!(loser.code(), "FORBIDDEN");
    error_code(
        service
            .authenticate(&winner.access_token, Audience::Owner)
            .await,
        "FORBIDDEN",
    );
    error_code(
        service.refresh_challenge(&winner.refresh_token).await,
        "FORBIDDEN",
    );
}

#[checklist_test_pg::pg_test]
async fn review_owner_recovery_serializes_with_an_approved_pair() {
    let fixture = Fixture::new().await;
    let pending = prepare_pending_owner_pair(&fixture).await;
    let service = &fixture.service;
    let replacement = Key::new();
    let target = replacement.target("review-recovered-owner", KeyPurpose::OwnerSigning);
    let mut recovery = credentials(service)
        .recovery_challenge(&fixture.operator, &target)
        .await
        .expect("offline recovery challenge")
        .envelope;
    recovery.command_id = Uuid::new_v4();
    let recovery = RecoveryFinish {
        target,
        replacement_key: replacement.public(),
        challenge_id: recovery.challenge_id,
        command_id: recovery.command_id,
        recovery_signature: fixture.recovery_key.sign(&recovery),
        replacement_signature: replacement.sign(&recovery),
    };
    let (pair_result, recovery_result) = tokio::join!(
        service.finish_pair(Audience::Owner, pending),
        credentials(service).recover_owner(&fixture.operator, recovery)
    );
    let new_owner = recovery_result.expect("offline recovery must commit");
    service
        .authenticate(&new_owner.access_token, Audience::Owner)
        .await
        .expect("replacement must be current");
    error_code(
        service
            .authenticate(&fixture.owner.access_token, Audience::Owner)
            .await,
        "FORBIDDEN",
    );
    match pair_result {
        Ok(prior_owner) => {
            error_code(
                service
                    .authenticate(&prior_owner.access_token, Audience::Owner)
                    .await,
                "FORBIDDEN",
            );
        }
        Err(refusal) => assert_eq!(refusal.code(), "FORBIDDEN"),
    }
    let live_devices: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.issuer_bindings WHERE kind='owner_device' AND revoked_at IS NULL",
    ).fetch_one(&fixture.pool).await.expect("count active synthetic owners");
    assert_eq!(live_devices, 1);
}

async fn prepare_pending_owner_pair(fixture: &Fixture) -> PairFinish {
    let service = &fixture.service;
    let pair_key = Key::new();
    let pending_target = pair_key.target("review-pending-owner", KeyPurpose::OwnerSigning);
    let purpose = EnrollmentPurpose::AdditionalOwner;
    let approval_args = json!({"purpose":purpose,"target":pending_target,"machine":null});
    let approved_command = sign_command(
        fixture,
        "POST /v1/auth/owner/enrollments",
        None,
        &approval_args,
    )
    .await;
    let (_, approved) = service
        .approve_enrollment(
            &fixture.owner.access_token,
            approved_command.mutation(),
            pending_target,
            None,
            purpose,
        )
        .await
        .expect("signed owner approval");
    let approved = approved.expect("pair approval");
    let mut pending = service
        .pair_challenge(Audience::Owner, pair_start(&approved, &pair_key))
        .await
        .expect("pending owner challenge")
        .envelope;
    pending.command_id = Uuid::new_v4();
    pair_finish(&approved, &pair_key, &pending)
}
