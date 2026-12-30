//! Atomicity proofs: an injected failure between Draft ticket creation and `external_items`
//! record write rolls back cleanly (leaving neither ticket, record, attachment, Epic, Triage,
//! nor tag), and retrying creates exactly one ticket with deterministic UUIDv5 `command_id`.

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    CredentialKind, ExternalItem, ExternalScope, ExternalVisibility, FakeIssueSource,
    FakeItemRecord, IntegrationProviderManifest, LinkMappingConfig, ResolvedCredential, StartMode,
};
use checklist_integration_edge::EdgeCredentialInput;
use checklist_integration_intake::{FetchLinkContext, commit_prepared_in_tx};
use checklist_store_integrations::IntakeOutcome;
use time::OffsetDateTime;

use super::builders::{fake_edge_credential, fake_manifest, make_github_item, valid_fake_config};
use super::driver::{IntakeLinkRequest, IntakeTestService};
use super::fixture::IntakeFixture;

#[checklist_test_pg::integration_test]
async fn injected_failure_between_ticket_and_external_item_write_rolls_back_cleanly() {
    let fx = IntakeFixture::open().await;
    let (_, link_id, service, _, _) =
        seed_atomic_case(&fx, "acme/atomic", "404", "Atomicity test").await;

    install_failing_external_item_trigger(&fx).await;
    assert!(
        service
            .intake_link(&IntakeLinkRequest::new(&link_id, "attempt-1"))
            .await
            .is_err()
    );
    assert_zero_domain_rows(&fx).await;
    remove_failing_external_item_trigger(&fx).await;

    let retried = service
        .intake_link(&IntakeLinkRequest::new(&link_id, "attempt-2"))
        .await
        .unwrap();
    assert_eq!(retried.new, 1);
    assert_exactly_one_imported_bundle(&fx).await;
    let third = service
        .intake_link(&IntakeLinkRequest::new(&link_id, "attempt-3"))
        .await
        .unwrap();
    assert_eq!(third.new, 0);
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn rollback_after_commit_prepared_in_tx_leaves_nothing_and_retry_creates_one() {
    let fx = IntakeFixture::open().await;
    let (conn_id, link_id, service, manifest, item) =
        seed_atomic_case(&fx, "acme/tx", "808", "Tx rollback test").await;
    let link = fx.store.get_link(&link_id).await.unwrap();
    let (scope, cred) = tx_scope_and_cred(&conn_id);
    let ctx = FetchLinkContext {
        provider_id: "github",
        scope: &scope,
        credential: &cred,
        correlation_id: "tx-rb",
        observed_at: OffsetDateTime::now_utc(),
    };
    let prepared = service
        .prepare_item(&link, &manifest, ctx, &item, &LinkMappingConfig::default())
        .await
        .unwrap();
    let mut tx = fx.pool.begin().await.unwrap();
    let uncommitted = commit_prepared_in_tx(&mut tx, &prepared).await.unwrap();
    assert!(matches!(uncommitted.outcome, IntakeOutcome::Created { .. }));
    assert_eq!(uncommitted.attachments_persisted, 1);
    tx.rollback().await.unwrap();
    assert_zero_domain_rows(&fx).await;

    let rep = service
        .intake_link(&IntakeLinkRequest::new(&link_id, "tx-retry"))
        .await
        .unwrap();
    assert_eq!(rep.new, 1);
    assert_exactly_one_imported_bundle(&fx).await;
    fx.teardown().await;
}

async fn seed_atomic_case(
    fx: &IntakeFixture,
    scope: &str,
    id: &str,
    title: &str,
) -> (
    String,
    String,
    IntakeTestService,
    IntegrationProviderManifest,
    ExternalItem,
) {
    let conn_id = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let link_id = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", scope),
            StartMode::AllOpen,
            25,
        )
        .await;
    let item = make_github_item(scope, id, title, "Body", OffsetDateTime::now_utc());
    let manifest = fake_manifest(
        "github",
        "GitHub",
        "GitHub issues",
        "github.com",
        &["github.com"],
    );
    let cfg = valid_fake_config(
        "tok",
        "github.com",
        scope,
        vec![FakeItemRecord {
            item: item.clone(),
            is_pull_request: false,
            deleted_or_transferred: false,
        }],
        BTreeMap::new(),
    );
    let creds = BTreeMap::from([(
        conn_id.clone(),
        ResolvedCredential::new(CredentialKind::FineGrainedPat, "tok", "github.com"),
    )]);
    let (service, _) = fx.build_service(
        vec![Arc::new(FakeIssueSource::new(manifest.clone(), cfg))],
        creds,
    );
    (conn_id, link_id, service, manifest, item)
}

fn tx_scope_and_cred(conn_id: &str) -> (ExternalScope, EdgeCredentialInput) {
    (
        ExternalScope {
            canonical_id: "acme/tx".into(),
            display_name: "acme/tx".into(),
            visibility: ExternalVisibility::Private,
            host: "github.com".into(),
            metadata: BTreeMap::new(),
        },
        fake_edge_credential(conn_id),
    )
}

async fn install_failing_external_item_trigger(fx: &IntakeFixture) {
    sqlx::raw_sql(
        "CREATE OR REPLACE FUNCTION checklist.test_fail_external_item_insert()
         RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             RAISE EXCEPTION 'injected_failure_before_external_item_write';
         END;
         $$;
         CREATE TRIGGER cl748_fail_ext_item
             BEFORE INSERT ON checklist.external_items
             FOR EACH ROW EXECUTE FUNCTION checklist.test_fail_external_item_insert();",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn remove_failing_external_item_trigger(fx: &IntakeFixture) {
    sqlx::raw_sql(
        "DROP TRIGGER cl748_fail_ext_item ON checklist.external_items;
         DROP FUNCTION checklist.test_fail_external_item_insert();",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn assert_exactly_one_imported_bundle(fx: &IntakeFixture) {
    for table in ["tickets", "external_items", "attachments"] {
        let count = fx
            .count_table(&format!(
                "SELECT count(*) FROM checklist.{table} WHERE project_id = 'proj-intake'"
            ))
            .await;
        assert_eq!(count, 1, "expected 1 row in checklist.{table} after retry");
    }
}

async fn assert_zero_domain_rows(fx: &IntakeFixture) {
    for table in [
        "tickets",
        "external_items",
        "attachments",
        "epics",
        "triages",
        "tags",
    ] {
        let count = fx
            .count_table(&format!(
                "SELECT count(*) FROM checklist.{table} WHERE project_id = 'proj-intake'"
            ))
            .await;
        assert_eq!(count, 0, "rollback must leave 0 rows in checklist.{table}");
    }
}
