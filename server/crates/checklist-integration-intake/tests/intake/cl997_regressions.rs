//! CL-997 regression test proving `commit_prepared_in_tx` acquires `lock_record_order`
//! before inserting extra tags into `checklist.tags`.

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    CredentialKind, ExternalScope, FakeIssueSource, FakeItemRecord, LinkMappingConfig,
    ResolvedCredential, StartMode,
};
use checklist_integration_intake::{
    FetchLinkContext, PreparedIntakeItem, build_edge_credential, commit_prepared_atomic,
    commit_prepared_in_tx,
};
use checklist_store_integrations::IntakeOutcome;
use time::OffsetDateTime;

use super::builders::{fake_manifest, make_github_item, valid_fake_config};
use super::driver::IntakeTestService;
use super::fixture::IntakeFixture;

const RECORD_ORDER_LOCK: i64 = 0x434c_5245_434f_5244;

#[checklist_test_pg::integration_test]
async fn extra_tag_insert_acquires_record_order_lock_before_inserting_tag() {
    let fx = IntakeFixture::open().await;
    let prepared = prepare_item_with_extra_tag(&fx, "must-hold-order-lock").await;
    assert_blocked_by_record_order_lock(&fx, &prepared, "must-hold-order-lock").await;

    let (outcome, _) = commit_prepared_atomic(&fx.primary, &prepared)
        .await
        .unwrap();
    assert!(matches!(outcome, IntakeOutcome::Created { .. }));
    assert_eq!(count_tag(&fx, "must-hold-order-lock").await, 1);
    fx.teardown().await;
}

async fn prepare_item_with_extra_tag(fx: &IntakeFixture, tag_name: &str) -> PreparedIntakeItem {
    let now = OffsetDateTime::now_utc();
    let (conn_id, link_id, manifest, item, service) = seed_lock_order_service(fx, now).await;
    let link = service.store().get_link(&link_id).await.unwrap();
    let conn = service.store().get_connection(&conn_id).await.unwrap();
    let storage = service
        .store()
        .load_connection_credential(&conn_id)
        .await
        .unwrap()
        .unwrap();
    let edge_cred = build_edge_credential(&conn, &storage);
    let scope = ExternalScope {
        canonical_id: link.external_scope.clone(),
        display_name: link.scope_display.clone(),
        visibility: link.visibility,
        host: link.host.clone(),
        metadata: BTreeMap::new(),
    };
    let ctx = FetchLinkContext {
        provider_id: "github",
        scope: &scope,
        credential: &edge_cred,
        correlation_id: "corr-lock-order",
        observed_at: now,
    };
    let mapping = LinkMappingConfig {
        extra_tags: vec![tag_name.to_owned()],
        ..LinkMappingConfig::default()
    };
    service
        .prepare_item(&link, &manifest, ctx, &item, &mapping)
        .await
        .unwrap()
}

async fn seed_lock_order_service(
    fx: &IntakeFixture,
    now: OffsetDateTime,
) -> (
    String,
    String,
    checklist_integration_core::IntegrationProviderManifest,
    checklist_integration_core::ExternalItem,
    IntakeTestService,
) {
    let conn_id = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let link_id = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", "acme/lock-order"),
            StartMode::AllOpen,
            25,
        )
        .await;
    let item = make_github_item(
        "acme/lock-order",
        "77",
        "Lock order check",
        "Verify lock_record_order precedes extra tag insert.",
        now,
    );
    let manifest = fake_manifest(
        "github",
        "GitHub",
        "GitHub issues",
        "github.com",
        &["github.com"],
    );
    let records = vec![FakeItemRecord {
        item: item.clone(),
        is_pull_request: false,
        deleted_or_transferred: false,
    }];
    let cfg = valid_fake_config(
        "tok-lock",
        "github.com",
        "acme/lock-order",
        records,
        BTreeMap::new(),
    );
    let cred = ResolvedCredential::new(CredentialKind::FineGrainedPat, "tok-lock", "github.com");
    let sources = vec![Arc::new(FakeIssueSource::new(manifest.clone(), cfg))];
    let (service, _) = fx.build_service(sources, BTreeMap::from([(conn_id.clone(), cred)]));
    (conn_id, link_id, manifest, item, service)
}

async fn assert_blocked_by_record_order_lock(
    fx: &IntakeFixture,
    prepared: &PreparedIntakeItem,
    tag_name: &str,
) {
    let mut holder = fx.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(RECORD_ORDER_LOCK)
        .execute(&mut *holder)
        .await
        .unwrap();

    let mut blocked_tx = fx.pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '100ms'")
        .execute(&mut *blocked_tx)
        .await
        .unwrap();
    let err = commit_prepared_in_tx(&mut blocked_tx, prepared)
        .await
        .err()
        .expect("must block on RECORD_ORDER_LOCK before inserting extra tag");
    let text = format!("{err:?}");
    assert!(
        text.contains("55P03") || text.contains("lock"),
        "expected lock_timeout on RECORD_ORDER_LOCK, got {text}"
    );
    blocked_tx.rollback().await.unwrap();
    holder.commit().await.unwrap();
    assert_eq!(count_tag(fx, tag_name).await, 0);
}

async fn count_tag(fx: &IntakeFixture, name: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*)::bigint FROM checklist.tags
         WHERE project_id = 'proj-intake' AND name = $1",
    )
    .bind(name)
    .fetch_one(&fx.pool)
    .await
    .unwrap()
}
