use crate::identity_fixture::{Fixture, MACHINE_ID};
use checklist_domain::identity::Permission;
use checklist_store_records::importer::{
    Error, RestoreVerification, Signed, digest, fence_restored_application,
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

struct VerifierKey(EcdsaKeyPair);

impl VerifierKey {
    fn generate() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        Self(
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                .unwrap(),
        )
    }

    fn public(&self) -> &[u8] {
        self.0.public_key().as_ref()
    }

    fn sign(&self, statement: RestoreVerification) -> Signed<RestoreVerification> {
        let message = Signed::message("isolated-application-restore", &statement).unwrap();
        let signature = self.0.sign(&SystemRandom::new(), &message).unwrap();
        Signed {
            statement,
            signature: signature.as_ref().to_vec(),
        }
    }
}

pub(crate) async fn verified_application_restore_stays_fenced_and_revokes_old_authority() {
    let fixture = Fixture::new().await;
    seed_active_worker_session(&fixture).await;
    let identity = fixture.store.identity();
    let expires_at = (OffsetDateTime::now_utc() + Duration::minutes(10))
        .format(&Rfc3339)
        .unwrap();
    let statement = RestoreVerification {
        server: identity.server_id,
        source_incarnation: identity.incarnation,
        destination_incarnation: Uuid::new_v4(),
        destination_build: digest(b"fixture-restore-build"),
        backup_generation: "synthetic-backup".into(),
        backup_manifest_digest: digest(b"fixture backup manifest"),
        database_dump_digest: digest(b"fixture verified PostgreSQL dump"),
        object_graph_digest: digest(b"fixture verified object graph"),
        expires_at,
        discrepancies: 0,
    };
    let verifier = VerifierKey::generate();
    let other = VerifierKey::generate();
    let proof = verifier.sign(statement);

    assert!(matches!(
        fence_restored_application(&fixture.pool, verifier.public(), &proof).await,
        Err(Error::Fenced)
    ));
    fixture.store.fence().await.unwrap();
    assert!(matches!(
        fence_restored_application(&fixture.pool, other.public(), &proof).await,
        Err(Error::Unproved(_))
    ));

    let restored = fence_restored_application(&fixture.pool, verifier.public(), &proof)
        .await
        .unwrap();
    assert_eq!(
        restored.incarnation,
        proof.statement.destination_incarnation
    );
    assert_eq!(
        fence_restored_application(&fixture.pool, verifier.public(), &proof)
            .await
            .unwrap(),
        restored
    );
    assert_restored_authority(&fixture.pool).await;
}

async fn seed_active_worker_session(fixture: &Fixture) {
    let _ = fixture.machine(Permission::Write).await;
    sqlx::query(
        "INSERT INTO checklist.sessions \
         (id, revision, principal, machine_id, provider, authorization_generation, state) \
         VALUES ($1, 1, $2, $3, 'codex', 1, 'active')",
    )
    .bind("session-restore")
    .bind("worker-restore")
    .bind(MACHINE_ID)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let active_sessions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.sessions WHERE state = 'active'")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(active_sessions, 1);
}

async fn assert_restored_authority(pool: &PgPool) {
    let mode: String = sqlx::query_scalar("SELECT admission_mode FROM checklist.installation")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(mode, "fenced");
    let epoch: i64 = sqlx::query_scalar("SELECT authority_epoch FROM checklist.installation")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(epoch, 2);
    for query in [
        "SELECT count(*) FROM checklist.issuer_keys WHERE revoked_at IS NULL",
        "SELECT count(*) FROM checklist.project_grants WHERE revoked_at IS NULL",
        "SELECT count(*) FROM checklist.identity_token_families WHERE revoked_at IS NULL",
        "SELECT count(*) FROM checklist.sessions WHERE state != 'fenced'",
    ] {
        let active: i64 = sqlx::query_scalar(query).fetch_one(pool).await.unwrap();
        assert_eq!(active, 0, "{query}");
    }
    let (session_state, session_gen): (String, i64) = sqlx::query_as(
        "SELECT state, authorization_generation FROM checklist.sessions WHERE id = $1",
    )
    .bind("session-restore")
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(session_state, "fenced");
    assert_eq!(session_gen, 2);
    let receipt: String = sqlx::query_scalar(
        "SELECT state FROM checklist.internal_receipts WHERE family='application_restore'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(receipt, "fenced");
}
