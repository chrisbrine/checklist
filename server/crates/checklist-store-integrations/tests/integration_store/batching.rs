//! CL-998 store regression tests for batched link, external-item, and maintenance-snapshot queries.

use checklist_integration_core::{ExternalVisibility, NormalizedExternalState};
use checklist_store_integrations::{
    CheckRunScopeKind, CheckRunState, CheckRunTrigger, ExternalItemDisposition,
    ExternalItemIdentity, RecordSkippedItemInput, StartCheckRunInput,
};
use time::OffsetDateTime;

use checklist_test_pg::integration_test;
use super::fixture::{PgFixture, sample_connection_input, sample_link_input};

#[integration_test]
async fn batched_links_external_items_and_maintenance_snapshot() {
    let fx = PgFixture::open().await;
    assert_batched_links(&fx).await;
    assert_batched_latest_items(&fx).await;
    assert_maintenance_snapshot(&fx).await;
    fx.teardown().await;
}

async fn assert_batched_links(fx: &PgFixture) {
    assert!(
        fx.store
            .list_links_for_projects(&[], None)
            .await
            .unwrap()
            .is_empty()
    );
    let gh = fx
        .store
        .create_connection(&sample_connection_input("github", "api.github.com"))
        .await
        .unwrap();
    let sn = fx
        .store
        .create_connection(&sample_connection_input("sentry", "sentry.io"))
        .await
        .unwrap();
    let l1 = fx
        .store
        .create_link(&sample_link_input(&gh.id, "proj-a", "acme/alpha", None))
        .await
        .unwrap();
    let mut l2_in = sample_link_input(&sn.id, "proj-b", "acme/beta", None);
    l2_in.provider_id = "sentry".into();
    l2_in.host = "sentry.io".into();
    let l2 = fx.store.create_link(&l2_in).await.unwrap();
    let l3 = fx
        .store
        .create_link(&sample_link_input(&gh.id, "proj-b", "acme/removed", None))
        .await
        .unwrap();
    fx.store.remove_link(&l3.id, l3.revision).await.unwrap();

    let pids = vec!["proj-a".to_owned(), "proj-b".to_owned()];
    let all = fx.store.list_links_for_projects(&pids, None).await.unwrap();
    assert_eq!(all.len(), 2);
    let ids: Vec<&str> = all.iter().map(|l| l.id.as_str()).collect();
    assert!(ids.contains(&l1.id.as_str()) && ids.contains(&l2.id.as_str()));

    let gh_only = fx
        .store
        .list_links_for_projects(&pids, Some("github"))
        .await
        .unwrap();
    assert_eq!(gh_only.len(), 1);
    assert_eq!(gh_only[0].id, l1.id);
}

async fn assert_batched_latest_items(fx: &PgFixture) {
    let conn = fx
        .store
        .create_connection(&sample_connection_input("github", "api.github.com"))
        .await
        .unwrap();
    let link = fx
        .store
        .create_link(&sample_link_input(&conn.id, "proj-a", "acme/gen", None))
        .await
        .unwrap();
    let now = OffsetDateTime::now_utc();
    for (eid, generation, key) in [
        ("10", 1, "#10-g1"),
        ("10", 2, "#10-g2"),
        ("20", 1, "#20-g1"),
    ] {
        let input = RecordSkippedItemInput {
            identity: ExternalItemIdentity {
                provider_id: "github".into(),
                host: "api.github.com".into(),
                external_scope: "acme/gen".into(),
                external_id: eid.into(),
                regression_generation: generation,
            },
            external_key: key.into(),
            short_ref: key.into(),
            url: format!("https://github.com/acme/gen/issues/{eid}"),
            project_id: "proj-a".into(),
            link_id: Some(link.id.clone()),
            disposition: ExternalItemDisposition::SkippedOnlyNew,
            normalized_state: NormalizedExternalState::Open,
            state_label: "Open".into(),
            visibility: ExternalVisibility::Private,
            counts: None,
            last_external_updated_at: Some(now),
            observed_at: now,
            content_sha256: [0x11; 32],
        };
        fx.store.record_skipped_item(&input).await.unwrap();
    }
    let eids = vec!["10".into(), "20".into(), "999".into()];
    let map = fx
        .store
        .lookup_latest_external_items("github", "api.github.com", "acme/gen", &eids)
        .await
        .unwrap();
    assert_eq!(map.len(), 2);
    assert_eq!(map["10"].identity.regression_generation, 2);
    assert_eq!(map["10"].external_key, "#10-g2");
    assert_eq!(map["20"].identity.regression_generation, 1);
    assert!(
        fx.store
            .lookup_latest_external_items("github", "api.github.com", "acme/gen", &[])
            .await
            .unwrap()
            .is_empty()
    );
}

async fn assert_maintenance_snapshot(fx: &PgFixture) {
    let started = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Global,
            project_id: None,
            trigger: CheckRunTrigger::Owner,
            triggered_by: "owner:snap".into(),
            observer_operation_id: None,
        })
        .await
        .unwrap();
    fx.store
        .mark_check_run_running(&started.run.id, 1)
        .await
        .unwrap();
    let snap = fx.store.run_maintenance_snapshot(&[], None).await.unwrap();
    assert_eq!(snap.reclaimed_count, 1);
    assert!(snap.active_runs.is_empty());
    assert!(snap.schedule.has_eligible_link);
    assert_eq!(
        snap.schedule.latest_global.as_ref().map(|r| r.state),
        Some(CheckRunState::Failed)
    );
}
