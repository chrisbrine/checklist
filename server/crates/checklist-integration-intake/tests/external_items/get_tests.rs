//! Tests for `external_item_get` (stored snapshot, `refresh: true` live fetch,
//! bounded truncation, paused-restore refusal, and zero note/ticket side effects).

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    FakeIssueSource, FakeItemRecord, IntegrationRefusalCode, NormalizedExternalState,
    ProjectedExternalState, ResolvedCredential,
};
use checklist_integration_intake::{
    EXTERNAL_ITEM_GET_MAX_BYTES, ExternalItemGetRequest, IntegrationIntakeService,
    MemoryAttachmentStager, SnapshotReader,
};
use checklist_store_integrations::pause_all_links_after_restore;
use time::OffsetDateTime;

use super::harness::{Cl755Fixture, PROJ, fake_config, github_item, github_manifest};

#[tokio::test]
async fn external_item_get_stored_and_refreshed_bounded_with_zero_side_effects() {
    let fx = Cl755Fixture::open().await;
    let now = OffsetDateTime::now_utc();
    let scope = "acme/widget";
    let secret = "tok-cl755-get";
    let item = github_item(scope, "42", "Widget crash", "Initial repro steps.", now);
    let env = fx.seed_github_env(scope, secret, item.clone()).await;
    let (task_id, ext_id) = env.import_item(&fx, &item).await;

    let before = (
        fx.count("SELECT count(*) FROM checklist.tickets").await,
        fx.count("SELECT count(*) FROM checklist.messages").await,
    );
    verify_stored_read(&env.service, &env.stager, &task_id, &ext_id).await;
    verify_refreshed_and_paused(&fx, (scope, secret, &ext_id, now), env.creds, before).await;
    fx.teardown().await;
}

async fn verify_stored_read(
    svc: &IntegrationIntakeService,
    stager: &Arc<MemoryAttachmentStager>,
    task_id: &str,
    ext_id: &str,
) {
    let stored = svc
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                task_id: Some(task_id.into()),
                refresh: false,
                ..Default::default()
            },
            Some(stager.as_ref() as &dyn SnapshotReader),
        )
        .await
        .unwrap();
    assert_eq!(stored.external_item_id, ext_id);
    assert!(!stored.refreshed && stored.live.is_none());
    assert!(
        stored
            .snapshot_excerpt
            .as_deref()
            .is_some_and(|s| s.contains("Widget crash"))
    );
    assert!(
        stored
            .attachments
            .iter()
            .any(|a| a.is_snapshot && a.filename == "external-snapshot.json")
    );
}

async fn verify_refreshed_and_paused(
    fx: &Cl755Fixture,
    (scope, secret, ext_id, now): (&str, &str, &str, OffsetDateTime),
    creds: BTreeMap<String, ResolvedCredential>,
    (tickets_before, messages_before): (i64, i64),
) {
    let svc2 = build_updated_service(fx, scope, secret, now, creds);
    verify_refreshed_read(
        fx,
        &svc2,
        (scope, ext_id),
        (tickets_before, messages_before),
    )
    .await;
    verify_paused_refusal(fx, &svc2, ext_id).await;
}

fn build_updated_service(
    fx: &Cl755Fixture,
    scope: &str,
    secret: &str,
    now: OffsetDateTime,
    creds: BTreeMap<String, ResolvedCredential>,
) -> IntegrationIntakeService {
    let mut updated = github_item(
        scope,
        "42",
        "Widget crash (updated)",
        &"X".repeat(EXTERNAL_ITEM_GET_MAX_BYTES + 4096),
        now,
    );
    updated.normalized_state = NormalizedExternalState::Closed;
    updated.state_label = "Closed".into();
    let source2 = Arc::new(FakeIssueSource::new(
        github_manifest(),
        fake_config(
            secret,
            scope,
            vec![FakeItemRecord {
                item: updated,
                is_pull_request: false,
                deleted_or_transferred: false,
            }],
        ),
    ));
    fx.build_service(vec![source2], creds).0
}

async fn verify_refreshed_read(
    fx: &Cl755Fixture,
    svc2: &IntegrationIntakeService,
    (scope, ext_id): (&str, &str),
    (tickets_before, messages_before): (i64, i64),
) {
    let refreshed = svc2
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                external_item_id: Some(ext_id.into()),
                refresh: true,
                correlation_id: "cl755-refresh".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(refreshed.refreshed && refreshed.truncated);
    assert_eq!(refreshed.normalized_state, ProjectedExternalState::Closed);
    let live = refreshed.live.expect("live view returned on refresh=true");
    assert_eq!(live.title, "Widget crash (updated)");
    assert!(live.body_markdown.len() <= 24 * 1024);

    let by_coords = svc2
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                provider_id: Some("github".into()),
                host: Some("github.com".into()),
                external_scope: Some(scope.into()),
                external_id: Some("42".into()),
                refresh: false,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_coords.external_item_id, ext_id);
    assert_eq!(
        fx.count("SELECT count(*) FROM checklist.tickets").await,
        tickets_before
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM checklist.messages").await,
        messages_before
    );
}

async fn verify_paused_refusal(fx: &Cl755Fixture, svc2: &IntegrationIntakeService, ext_id: &str) {
    let mut conn = fx.pool.acquire().await.unwrap();
    pause_all_links_after_restore(&mut conn).await.unwrap();
    drop(conn);
    let paused_err = svc2
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                external_item_id: Some(ext_id.into()),
                refresh: true,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        paused_err.refusal_code(),
        Some(IntegrationRefusalCode::IntegrationLinkPausedRestore)
    );
}
