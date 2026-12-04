use crate::admission::{Owner, SignedCommit};
use checklist_domain::identity::Digest;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, SignedTransfer, Signer},
    reads::{Lease, Read, Representation},
    uploads::{CommitOperation, CommitOutcome, Rejection, Reserve, Upload},
    versions::{Error, Issuer, Kind, Objects},
};
use checklist_store_admission::{OperationState, ReceiptBody, ReceiptOutcome};
use checklist_transfer_edge::transfer_edge::{Authority as EdgeAuthority, Edge};
use reqwest::{Method, StatusCode, Url};
use rustls::{
    ServerConfig,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use serde_json::Value;
use sqlx::{
    ConnectOptions, PgPool, Postgres, Transaction,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{net::SocketAddr, str::FromStr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

const HOST: &str = "objects.test";
const ORIGIN: &str = "https://objects.test";
const CURSOR_KEY: &[u8; 32] = &[61; 32];
const BASELINE: &str = include_str!("../../../checklist-store-core/migrations/020000_baseline.sql");
const BASELINE_RESERVATIONS: &str =
    include_str!("../../../checklist-store-core/migrations/020001_baseline_reservations.sql");
const BASELINE_TRANSFERS: &str =
    include_str!("../../../checklist-store-core/migrations/020002_baseline_transfers.sql");
const IDENTITY: &str = include_str!("../../../checklist-store-core/migrations/020100_identity.sql");
const LIFECYCLE: &str =
    include_str!("../../../checklist-store-core/migrations/040100_object_lifecycle.sql");
const FIXTURE: &str = include_str!("../../fixtures/4A/managed-range.json");

#[path = "gate_cases.rs"]
mod cases;
#[path = "gate_fixture.rs"]
mod fixture;

use cases::*;
use fixture::{Fixture, Gateway, issuer};

#[tokio::test]
async fn lifecycle() {
    timeout(Duration::from_secs(90), run())
        .await
        .expect("bounded object lifecycle gate");
}

async fn run() {
    let started = Instant::now();
    let fixture = Fixture::new().await;
    let identity_owner = Owner::new(&fixture.pool, fixture.server, fixture.incarnation).await;
    let owner = identity_owner.id();
    fixture.grant_owner(owner).await;
    let gateway = fixture
        .gateway(fixture.garage, Duration::from_secs(60))
        .await;
    let shared: Value = serde_json::from_str(FIXTURE).unwrap();
    let bytes = shared["body"].as_str().unwrap().as_bytes();
    let first = verify_first_upload(&fixture, &gateway, &identity_owner, &shared, bytes).await;
    let winner =
        assert_competing_uploads_select_one_head(&fixture, &gateway, owner, &first, bytes).await;
    exercise_hold(&fixture, owner, &winner).await;
    for revoke in ["project", "issuer", "deadline"] {
        interrupted_read(&fixture, &winner, revoke).await;
    }
    println!(
        "4A competing versions, exact held old version, both-hop end proof, project/issuer revocation and hard deadline"
    );

    assert_wrong_bytes_quarantined(&fixture, &gateway, owner, &identity_owner, bytes).await;
    assert_expired_upload_unavailable(&fixture, &gateway, owner, &winner, bytes).await;
    attachment_conditionals(&fixture, &identity_owner, &first).await;
    println!(
        "4A wrong bytes and verified copy after expiry stay quarantined; lifecycle {:.2}s",
        started.elapsed().as_secs_f64()
    );
}

async fn assert_exact_upload(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    bytes: &[u8],
) -> Upload {
    let first = fixture.reserve(owner, bytes, None).await;
    let initial = fixture.put_handle(owner, &first).await.unwrap();
    let replay = fixture.put_handle(owner, &first).await.unwrap();
    assert!(initial.binding.locator == replay.binding.locator);
    assert!(
        initial
            .binding
            .locator
            .key()
            .starts_with(&format!("staging/{}/", first.upload_id))
    );
    assert!(initial.url.path().ends_with("/na%C3%AFve%20%2B%20file.txt"));
    assert_eq!(
        gateway.send(Method::PUT, &initial, bytes).await.status(),
        StatusCode::OK
    );
    fixture.wait_finished().await;
    assert_eq!(
        gateway.send(Method::PUT, &replay, bytes).await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(fixture.put_handle(owner, &first).await.is_none());
    first
}

async fn validate_commit_admission(
    fixture: &Fixture,
    owner: &str,
    commit: &SignedCommit<'_>,
    operation: CommitOperation,
) {
    commit.assert_state(operation, OperationState::Queued).await;
    assert_command(fixture, owner, operation, "queued", None).await;
}

async fn assert_bad_commit_proof_refused(
    fixture: &Fixture,
    owner: &str,
    operation: CommitOperation,
) {
    let mut db = fixture.tx().await;
    assert!(matches!(
        fixture
            .service
            .start_commit_operation(
                &mut db,
                &fixture.project,
                &issuer(owner),
                operation,
                "wrong digest"
            )
            .await,
        Err(Error::AdmissionRequired)
    ));
    db.rollback().await.unwrap();
    assert_command(fixture, owner, operation, "queued", None).await;
}

async fn assert_idempotent_copy(
    fixture: &Fixture,
    owner: &str,
    commit: &SignedCommit<'_>,
    operation: CommitOperation,
    proof: &str,
) {
    {
        let left = start_operation(fixture, owner, operation, proof)
            .await
            .unwrap();
        commit
            .assert_state(operation, OperationState::Running)
            .await;
        assert_command(fixture, owner, operation, "running", None).await;
        let right = start_operation(fixture, owner, operation, proof)
            .await
            .unwrap();
        let (one, two) = tokio::join!(fixture.service.copy(&left), fixture.service.copy(&right));
        let (one, two) = (one.unwrap(), two.unwrap());
        assert!(one.verified() || two.verified());
        // Lose the in-memory proof after Garage verifies the destination.
    }
    commit
        .assert_state(operation, OperationState::Running)
        .await;
    let replay = commit.submit(&fixture.service).await;
    assert!(
        matches!(
            replay.outcome,
            ReceiptOutcome::Operation(ref current)
                if current.id == operation.id && current.state == OperationState::Running
        ),
        "the same admission must still be running after verified bytes: {replay:?}"
    );
    assert_command(fixture, owner, operation, "running", None).await;
}

async fn recover_publication(
    fixture: &Fixture,
    owner: &str,
    operation: CommitOperation,
    proof: &str,
) {
    let recovery = start_operation(fixture, owner, operation, proof)
        .await
        .unwrap();
    let recovered = fixture.service.copy(&recovery).await.unwrap();
    assert!(recovered.verified());
    let mut db = fixture.tx().await;
    fixture
        .service
        .finish_commit_operation(
            &mut db,
            &fixture.project,
            &issuer(owner),
            operation,
            recovered,
        )
        .await
        .unwrap();
    // Roll back a lost publication transaction. No partial link or receipt survives.
    db.rollback().await.unwrap();
    assert_command(fixture, owner, operation, "running", None).await;
    let plan = start_operation(fixture, owner, operation, proof)
        .await
        .unwrap();
    let recovered = fixture.service.copy(&plan).await.unwrap();
    assert!(recovered.verified());
    finish_operation(fixture, owner, operation, recovered).await;
    assert_command(fixture, owner, operation, "succeeded", None).await;
}

async fn assert_published_receipt(
    fixture: &Fixture,
    owner: &str,
    first: &Upload,
    commit: &SignedCommit<'_>,
    operation: CommitOperation,
    proof: &str,
) {
    let completed = commit.receipt().await;
    let ReceiptOutcome::Operation(current) = &completed.outcome else {
        panic!("expected the original publication operation: {completed:?}");
    };
    assert_eq!(current.id, operation.id);
    let OperationState::Succeeded(ReceiptBody::Inline(body)) = &current.state else {
        panic!("expected a published upload receipt: {:?}", current.state);
    };
    assert_eq!(body["upload_id"], first.upload_id.to_string());
    assert_eq!(body["object_id"], first.object_id.to_string());
    assert_eq!(body["state"], "published");
    assert_eq!(commit.submit(&fixture.service).await, completed);
    assert!(
        start_operation(fixture, owner, operation, proof)
            .await
            .is_none()
    );
    assert_published_key_and_replay(fixture, owner, first, operation).await;
}

async fn assert_expired_range_refused(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    first: &Upload,
) {
    let short = fixture.lease(owner, first, 0, 1).await;
    let expired = fixture.get_handle(owner, &short).await.unwrap();
    sqlx::query(
        "UPDATE checklist.transfer_grants SET created_at=clock_timestamp()-interval '2 seconds',
        expires_at=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(grant_id(&expired))
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        gateway.send(Method::GET, &expired, &[]).await.status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE checklist.storage_holds SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(&short.read_hold_id).execute(&fixture.pool).await.unwrap();
    assert!(fixture.get_handle(owner, &short).await.is_none());
    println!("4A canonical clipped range, whole SHA-256, cleaned refusal, grant and hold expiry");
}

async fn assert_competing_uploads_select_one_head(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    first: &Upload,
    bytes: &[u8],
) -> Upload {
    let large = vec![5; 64 * 1024];
    let second = fixture.reserve(owner, &large, Some(first)).await;
    let third = fixture.reserve(owner, &large, Some(first)).await;
    assert_eq!((second.object_version, third.object_version), (2, 3));
    let snapshot = fixture.lease(owner, first, 0, 4).await;
    let before = fixture.get_handle(owner, &snapshot).await.unwrap();
    put_competing_uploads(fixture, gateway, owner, [&second, &third], &large).await;
    let winner = commit_competing_uploads(fixture, owner, &second, &third).await;
    assert_eq!(cleanup_receipt(fixture, winner.upload_id).await, None);
    assert_eq!(cleanup_receipt(fixture, first.upload_id).await, None);
    assert_held_version_remains(fixture, gateway, owner, &snapshot, &before, bytes).await;
    winner
}

async fn assert_wrong_bytes_quarantined(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    identity_owner: &Owner,
    bytes: &[u8],
) {
    let bad = fixture.reserve(owner, bytes, None).await;
    let signed = fixture.put_handle(owner, &bad).await.unwrap();
    let wrong = vec![0; bytes.len()];
    assert!(
        !gateway
            .send(Method::PUT, &signed, &wrong)
            .await
            .status()
            .is_success()
    );
    fixture.wait_finished().await;
    assert_wrong_bytes_commit_failed(fixture, owner, identity_owner, &bad).await;
}

async fn assert_expired_upload_unavailable(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    winner: &Upload,
    bytes: &[u8],
) {
    let expiry = fixture.reserve(owner, bytes, Some(winner)).await;
    let signed = fixture.put_handle(owner, &expiry).await.unwrap();
    assert_eq!(
        gateway.send(Method::PUT, &signed, bytes).await.status(),
        StatusCode::OK
    );
    fixture.wait_finished().await;
    assert_verified_copy_expires(fixture, owner, &expiry).await;
}

async fn verify_first_upload(
    fixture: &Fixture,
    gateway: &Gateway,
    identity_owner: &Owner,
    shared: &Value,
    bytes: &[u8],
) -> Upload {
    let owner = identity_owner.id();
    let first = assert_exact_upload(fixture, gateway, owner, bytes).await;
    let commit = identity_owner
        .sign_commit(&fixture.project, first.upload_id)
        .await;
    let operation = commit.admit(&fixture.service).await;
    let proof = commit.proof_digest();
    validate_commit_admission(fixture, owner, &commit, operation).await;
    assert_bad_commit_proof_refused(fixture, owner, operation).await;
    assert_idempotent_copy(fixture, owner, &commit, operation, &proof).await;
    recover_publication(fixture, owner, operation, &proof).await;
    assert_published_receipt(fixture, owner, &first, &commit, operation, &proof).await;
    compare_range(fixture, gateway, owner, &first, shared).await;
    agent_range(fixture, gateway, &first, bytes).await;
    assert_expired_range_refused(fixture, gateway, owner, &first).await;
    first
}

async fn assert_published_key_and_replay(
    fixture: &Fixture,
    owner: &str,
    first: &Upload,
    operation: CommitOperation,
) {
    let final_key: String =
        sqlx::query_scalar("SELECT object_key FROM checklist.objects WHERE id=$1")
            .bind(first.object_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(
        final_key,
        format!(
            "projects/{}/tickets/{}/attachment/{}/v1/naïve + file.txt",
            fixture.project, fixture.ticket, first.object_series_id
        )
    );
    let after = prepare(fixture, owner, first, operation.command).await;
    assert_eq!(
        published(
            finish(fixture, owner, fixture.service.copy(&after).await.unwrap())
                .await
                .unwrap()
        )
        .object_id,
        first.object_id
    );
    println!(
        "4A command pending after staged copy and verified bytes, exact publication after lost result and rollback"
    );
}

async fn put_competing_uploads(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    uploads: [&Upload; 2],
    large: &[u8],
) {
    for upload in uploads {
        let signed = fixture.put_handle(owner, upload).await.unwrap();
        assert_eq!(
            gateway.send(Method::PUT, &signed, large).await.status(),
            StatusCode::OK
        );
        fixture.wait_finished().await;
    }
}

async fn commit_competing_uploads(
    fixture: &Fixture,
    owner: &str,
    second: &Upload,
    third: &Upload,
) -> Upload {
    let second_id = claim(fixture, owner, second).await;
    let third_id = claim(fixture, owner, third).await;
    let second_commit = prepare(fixture, owner, second, second_id).await;
    let third_commit = prepare(fixture, owner, third, third_id).await;
    let second_copy = fixture.service.copy(&second_commit).await.unwrap();
    let third_copy = fixture.service.copy(&third_commit).await.unwrap();
    assert!(second_copy.verified() && third_copy.verified());
    let (one, two) = tokio::join!(
        finish(fixture, owner, second_copy),
        finish(fixture, owner, third_copy),
    );
    let (winner, loser, loser_id) = match (one.unwrap(), two.unwrap()) {
        (CommitOutcome::Published(winner), CommitOutcome::Rejected(Rejection::TargetChanged)) => {
            (winner, third, third_id)
        }
        (CommitOutcome::Rejected(Rejection::TargetChanged), CommitOutcome::Published(winner)) => {
            (winner, second, second_id)
        }
        _ => panic!("series lock did not select one exact head"),
    };
    assert_losing_version_quarantined(fixture, owner, loser, loser_id).await;
    winner
}

async fn assert_losing_version_quarantined(
    fixture: &Fixture,
    owner: &str,
    loser: &Upload,
    loser_id: Uuid,
) {
    assert_cleanup(fixture, loser, loser_id, "REVISION_CONFLICT").await;
    let replay = prepare(fixture, owner, loser, loser_id).await;
    assert!(matches!(
        finish(fixture, owner, fixture.service.copy(&replay).await.unwrap())
            .await
            .unwrap(),
        CommitOutcome::Rejected(Rejection::TargetChanged)
    ));
}

async fn assert_wrong_bytes_commit_failed(
    fixture: &Fixture,
    owner: &str,
    identity_owner: &Owner,
    bad: &Upload,
) {
    let bad_commit = identity_owner
        .sign_commit(&fixture.project, bad.upload_id)
        .await;
    let bad_operation = bad_commit.admit(&fixture.service).await;
    let bad_proof = bad_commit.proof_digest();
    let bad_commit = start_operation(fixture, owner, bad_operation, &bad_proof)
        .await
        .unwrap();
    let observed = fixture.service.copy(&bad_commit).await.unwrap();
    assert_command(fixture, owner, bad_operation, "running", None).await;
    finish_operation(fixture, owner, bad_operation, observed).await;
    assert_command(
        fixture,
        owner,
        bad_operation,
        "failed",
        Some("SOURCE_CHANGED"),
    )
    .await;
    assert!(
        start_operation(fixture, owner, bad_operation, &bad_proof)
            .await
            .is_none()
    );
    assert_cleanup(fixture, bad, bad_operation.command, "SOURCE_CHANGED").await;
}

async fn assert_verified_copy_expires(fixture: &Fixture, owner: &str, expiry: &Upload) {
    let expiry_id = claim(fixture, owner, expiry).await;
    let before_crash = prepare(fixture, owner, expiry, expiry_id).await;
    assert!(
        fixture
            .service
            .copy(&before_crash)
            .await
            .unwrap()
            .verified()
    );
    sqlx::query("UPDATE checklist.uploads SET expires_at=clock_timestamp() WHERE id=$1")
        .bind(expiry.upload_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let recovered = prepare(fixture, owner, expiry, expiry_id).await;
    let recovered = fixture.service.copy(&recovered).await.unwrap();
    assert!(recovered.verified());
    assert!(matches!(
        finish(fixture, owner, recovered).await.unwrap(),
        CommitOutcome::Rejected(Rejection::Expired)
    ));
    assert_cleanup(fixture, expiry, expiry_id, "OBJECT_UNAVAILABLE").await;
}

async fn assert_held_version_remains(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    snapshot: &Lease,
    before: &SignedTransfer,
    bytes: &[u8],
) {
    assert!(fixture.get_handle(owner, snapshot).await.is_none());
    assert_eq!(
        gateway
            .send(Method::GET, before, &[])
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        &bytes[..4]
    );
    fixture.wait_finished().await;
}

// Use the already-provisioned public test credentials from the 2C fixture.
fn fixture_constant(name: &str) -> &'static str {
    include_str!("../../../checklist-transfer-edge/src/transfer_edge/qualification/mod.rs")
        .lines()
        .find_map(|line| {
            line.strip_prefix("const ")?
                .strip_prefix(name)?
                .strip_prefix(": &str = \"")?
                .strip_suffix("\";")
        })
        .expect("known public fixture constant")
}
