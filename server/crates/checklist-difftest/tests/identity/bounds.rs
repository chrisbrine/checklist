use super::fixtures::*;
use checklist_domain::identity::Audience;
use checklist_store_identity::ReauthenticateFinish;
use serde_json::json;
use uuid::Uuid;

async fn ok_terminal_work() -> Result<
    checklist_store_admission::TransactionWork<checklist_store_admission::CommandOutcome>,
    checklist_store_core::Error,
> {
    Ok(terminal())
}

async fn panic_on_replay() -> Result<
    checklist_store_admission::TransactionWork<checklist_store_admission::CommandOutcome>,
    checklist_store_core::Error,
> {
    panic!("receipt recovery cannot execute again")
}

#[checklist_test_pg::pg_test]
async fn absent_fresh_owner_proof_creates_no_receipt_or_proof() {
    let f = Fixture::new().await;
    let args = json!({});
    let signed = sign_command(&f, "fixture_owner", None, &args).await;
    let mut command = signed.command("fixture_owner", None, &args);
    command.signature = None;
    error_code(
        f.service
            .submit_owner(&f.owner.access_token, command, |_, _| {
                Box::pin(ok_terminal_work())
            })
            .await,
        "OWNER_PROOF_REFUSED",
    );
    assert_eq!(f.count_owner_proofs().await, 0);
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.commands")
        .fetch_one(&f.pool)
        .await
        .expect("no receipt on proof refusal");
    assert_eq!(receipts, 0);
    f.service
        .submit_owner(
            &f.owner.access_token,
            signed.command("fixture_owner", None, &args),
            |_, _| Box::pin(ok_terminal_work()),
        )
        .await
        .expect("valid fresh proof");
    let mut replay = signed.command("fixture_owner", None, &args);
    replay.signature = None;
    f.service
        .submit_owner(&f.owner.access_token, replay, |_, _| {
            Box::pin(panic_on_replay())
        })
        .await
        .expect("receipt recovery needs no new proof");
    assert_eq!(f.count_owner_proofs().await, 1);
}

#[checklist_test_pg::pg_test]
async fn reauth_four_row_window_reuses_unused_and_retires_expired_rows() {
    let f = Fixture::new().await;
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..4 {
        let issued = f
            .service
            .reauth_challenge(OWNER_ID)
            .await
            .expect("issue within window");
        assert!(ids.insert(issued.envelope.challenge_id));
    }
    let reused = f
        .service
        .reauth_challenge(OWNER_ID)
        .await
        .expect("reuse at cap");
    assert!(ids.contains(&reused.envelope.challenge_id));
    let mut envelope = reused.envelope;
    envelope.command_id = Uuid::new_v4();
    f.service
        .finish_reauth(ReauthenticateFinish {
            issuer_id: OWNER_ID.to_owned(),
            challenge_id: envelope.challenge_id,
            command_id: envelope.command_id,
            signature: f.owner_key.sign(&envelope),
        })
        .await
        .expect("reuse is signable");
    let next = f
        .service
        .reauth_challenge(OWNER_ID)
        .await
        .expect("remaining unused challenge");
    assert!(ids.contains(&next.envelope.challenge_id));
    assert_ne!(next.envelope.challenge_id, envelope.challenge_id);
    sqlx::query("UPDATE checklist.auth_challenges SET used_at=clock_timestamp() WHERE issuer_id=$1 AND purpose='owner_reauth'")
        .bind(OWNER_ID).execute(&f.pool).await.expect("fixture consumes remaining slots");
    error_code(f.service.reauth_challenge(OWNER_ID).await, "CONFLICT");
    sqlx::query("UPDATE checklist.auth_challenges SET expires_at=clock_timestamp()-interval '1 second' WHERE issuer_id=$1 AND purpose='owner_reauth'")
        .bind(OWNER_ID).execute(&f.pool).await.expect("fixture reaches expiry boundary");
    let fresh = f
        .service
        .reauth_challenge(OWNER_ID)
        .await
        .expect("expired slots retire");
    assert!(!ids.contains(&fresh.envelope.challenge_id));
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.auth_challenges WHERE issuer_id=$1 AND purpose='owner_reauth'")
        .bind(OWNER_ID).fetch_one(&f.pool).await.expect("expired rows removed");
    assert_eq!(rows, 1);
}

#[checklist_test_pg::pg_test]
async fn authenticated_transaction_holds_family_until_completion_and_refuses_retirement() {
    let f = Fixture::new().await;
    let (tx, subject) = f
        .service
        .authenticate_transaction(&f.owner.access_token, Audience::Owner)
        .await
        .expect("current bearer transaction");
    assert_eq!(subject.issuer_id(), OWNER_ID);
    let retirement = async {
        sqlx::query("UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp() WHERE issuer_id=$1")
            .bind(OWNER_ID).execute(&f.pool).await.expect("retire family");
    };
    let mut retirement = std::pin::pin!(retirement);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut retirement)
            .await
            .is_err()
    );
    tx.commit()
        .await
        .expect("protected operation commits first");
    tokio::time::timeout(std::time::Duration::from_secs(5), retirement)
        .await
        .expect("retirement completes after commit");
    assert!(
        f.service
            .authenticate_transaction(&f.owner.access_token, Audience::Owner)
            .await
            .is_err()
    );
}

fn retention_routes(f: &Fixture) -> checklist_api_backup::object_retention::Routes {
    use checklist_object_operations::{
        backend::{BucketNames, Maintenance, MaintenanceEndpoint},
        versions::Objects,
    };
    let buckets = BucketNames::new("fixture-managed", "fixture-exports").expect("fixture buckets");
    // No object I/O occurs in bearer refusal cases.
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: "http://127.0.0.1:1",
            region: "fixture",
            key: "fixture",
            secret: "fixture",
            ca: None,
        },
        BucketNames::new("fixture-managed", "fixture-exports").expect("fixture buckets"),
        f.pool.clone(),
    )
    .expect("unused fixture maintenance client");
    checklist_api_backup::object_retention::Routes::new(
        f.service.clone(),
        f.pool.clone(),
        f.store.identity().incarnation,
        &[31; 32],
        std::sync::Arc::new(Objects::new(buckets, maintenance, None)),
    )
}

#[checklist_test_pg::pg_test]
async fn retired_bearer_refuses_every_retention_projection_and_owner_import_receipt() {
    use checklist_object_operations::portable_read::PartRequest;
    use checklist_store_core::AuthError;
    let f = Fixture::new().await;
    let routes = retention_routes(&f);
    sqlx::query("UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp() WHERE issuer_id=$1")
        .bind(OWNER_ID).execute(&f.pool).await.expect("retire synthetic bearer family");
    let access = &f.owner.access_token;
    let created = routes
        .create(access, PROJECT, &Default::default(), None)
        .await;
    assert!(matches!(
        created,
        Err(
            checklist_api_backup::object_retention::CreateError::Authentication(
                AuthError::Unauthenticated
            )
        )
    ));
    assert!(matches!(
        routes.page(access, PROJECT, "fixture-cursor", None).await,
        Err(AuthError::Unauthenticated)
    ));
    assert!(matches!(
        routes
            .result(access, PROJECT, Uuid::new_v4(), 0, None)
            .await,
        Err(AuthError::Unauthenticated)
    ));
    let part = PartRequest {
        export_id: Uuid::new_v4(),
        manifest_sha256: "00".repeat(32),
        part_id: Uuid::new_v4(),
    };
    assert!(matches!(
        routes.part(access, PROJECT, &part).await,
        Err(AuthError::Unauthenticated)
    ));
    let transfer = checklist_store_runtime::project_transfer::ProjectTransfer::new(
        f.store.clone(),
        f.service.clone(),
    );
    assert!(matches!(
        transfer
            .receipt(access, PROJECT, &json!({"receipt_id":"fixture-receipt"}))
            .await,
        Err(AuthError::Unauthenticated)
    ));
}
