use checklist_integration_core::{FakeSourceConfig, NormalizedExternalState, StartMode};
use checklist_store_integrations::ExternalItemDisposition::{Imported, SkippedOnlyNew};
use checklist_store_integrations::{EditLinkInput, IntegrationLinkRecord};
use time::{Duration, OffsetDateTime};

use crate::support::{
    TestHarness,
    sources::{TEST_HOST, TEST_PROVIDER, mock_item, mock_scope, valid_token_behavior},
};

const SCOPE: &str = "acme/start-mode";

fn edit(link: &IntegrationLinkRecord, start_mode: Option<StartMode>) -> EditLinkInput {
    EditLinkInput {
        id: link.id.clone(),
        expected_revision: link.revision,
        epic_mode: None,
        epic_id: None,
        epic_name_template: None,
        filters: None,
        start_mode,
        write_back_config: None,
        activity_notes_enabled: None,
        per_run_cap: None,
    }
}

fn around_cutoff(at: OffsetDateTime) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("cutoff".into(), valid_token_behavior("bot"));
    cfg.scopes.push(mock_scope(SCOPE));
    let items = [("1", -1), ("2", 0), ("3", 1)].map(|(id, seconds)| {
        let mut record = mock_item(
            SCOPE,
            id,
            NormalizedExternalState::Open,
            at + Duration::hours(1),
        );
        record.item.created_at = at + Duration::seconds(seconds);
        record
    });
    cfg.items.insert(SCOPE.into(), items.into());
    cfg
}

async fn stored_cutoff(fx: &TestHarness, id: &str) -> Option<OffsetDateTime> {
    sqlx::query_scalar("SELECT initial_cutoff_at FROM checklist.integration_links WHERE id = $1")
        .bind(id)
        .fetch_one(&fx.pool)
        .await
        .unwrap()
}

#[checklist_test_pg::integration_test]
async fn switching_to_only_new_before_first_check_uses_link_creation() {
    assert_switch_cutoff(false).await;
}

#[checklist_test_pg::integration_test]
async fn returning_to_only_new_discards_a_stale_all_open_cutoff() {
    assert_switch_cutoff(true).await;
}

async fn all_open_link(fx: &TestHarness, id: &str, stale_cutoff: bool) -> IntegrationLinkRecord {
    if stale_cutoff {
        // Older Only new -> All open edits left the first INSERT's separate clock reading.
        sqlx::query(
            "UPDATE checklist.integration_links
             SET initial_cutoff_at = created_at - interval '1 microsecond' WHERE id = $1",
        )
        .bind(id)
        .execute(&fx.pool)
        .await
        .unwrap();
    }
    let link = fx.store.get_link(id).await.unwrap();
    assert_eq!(link.start_mode, StartMode::AllOpen);
    assert!(!link.start_mode_locked);
    assert_eq!(link.initial_cutoff_at, None);
    let expected = stale_cutoff.then_some(link.created_at - Duration::microseconds(1));
    assert_eq!(stored_cutoff(fx, id).await, expected);
    link
}

async fn assert_switch_cutoff(stale_cutoff: bool) {
    let (fx, source, runtime, id) =
        TestHarness::start_swappable_runtime(SCOPE, vec![], "cutoff", "bot").await;
    let link = all_open_link(&fx, &id, stale_cutoff).await;
    let change = edit(&link, Some(StartMode::OnlyNew));
    let edited = fx.store.edit_link(&change).await.unwrap();
    assert_eq!(edited.initial_cutoff_at, Some(link.created_at));
    assert!(fx.store.edit_link(&change).await.is_err(), "stale revision");
    assert_eq!(stored_cutoff(&fx, &id).await, Some(link.created_at));
    source.replace(around_cutoff(link.created_at));
    assert_eq!(fx.run_global_check(&runtime).await, (1, 2, 0));
    assert_imported_only_newer(&fx).await;
    assert_mode_locked(&fx, &id).await;
    fx.teardown().await;
}

async fn assert_mode_locked(fx: &TestHarness, id: &str) {
    let locked = fx.store.get_link(id).await.unwrap();
    assert!(locked.start_mode_locked);
    let reverse = edit(&locked, Some(StartMode::AllOpen));
    assert_eq!(
        fx.store.edit_link(&reverse).await.unwrap_err().code(),
        "INVALID_INPUT"
    );
}

async fn assert_imported_only_newer(fx: &TestHarness) {
    for (external_id, expected) in [
        ("1", SkippedOnlyNew),
        ("2", SkippedOnlyNew),
        ("3", Imported),
    ] {
        let item = fx
            .store
            .lookup_latest_external_item(TEST_PROVIDER, TEST_HOST, SCOPE, external_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.disposition, expected);
        assert_eq!(item.task_id.is_some(), expected == Imported);
    }
}

#[checklist_test_pg::integration_test]
async fn unchanged_only_new_preserves_its_existing_cutoff() {
    let (fx, _, _, id) = TestHarness::start_swappable_runtime(SCOPE, vec![], "cutoff", "bot").await;
    sqlx::query(
        "UPDATE checklist.integration_links SET start_mode = 'only_new',
         initial_cutoff_at = created_at - interval '1 microsecond' WHERE id = $1",
    )
    .bind(&id)
    .execute(&fx.pool)
    .await
    .unwrap();
    let link = fx.store.get_link(&id).await.unwrap();
    let expected = Some(link.created_at - Duration::microseconds(1));
    let mut change = edit(&link, Some(StartMode::OnlyNew));
    change.per_run_cap = Some(23);
    let edited = fx.store.edit_link(&change).await.unwrap();
    assert_eq!(edited.initial_cutoff_at, expected);
    assert_eq!(stored_cutoff(&fx, &id).await, expected);
    assert_eq!(edited.per_run_cap, 23);
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn legacy_missing_cutoff_survives_reads_and_clears_on_all_open() {
    let (fx, _, _, id) = TestHarness::start_swappable_runtime(SCOPE, vec![], "cutoff", "bot").await;
    // Reproduce the stored shape left by older all_open -> only_new edits.
    sqlx::query("UPDATE checklist.integration_links SET start_mode = 'only_new' WHERE id = $1")
        .bind(&id)
        .execute(&fx.pool)
        .await
        .unwrap();
    let legacy = fx.store.get_link(&id).await.unwrap();
    assert_eq!(legacy.initial_cutoff_at, Some(legacy.created_at));
    let mut other = edit(&legacy, None);
    other.per_run_cap = Some(17);
    let kept = fx.store.edit_link(&other).await.unwrap();
    assert_eq!(kept.initial_cutoff_at, Some(legacy.created_at));
    assert_eq!(stored_cutoff(&fx, &id).await, Some(legacy.created_at));
    let reverse = edit(&kept, Some(StartMode::AllOpen));
    let all = fx.store.edit_link(&reverse).await.unwrap();
    assert_eq!(all.initial_cutoff_at, None);
    assert_eq!(stored_cutoff(&fx, &id).await, None);
    assert_eq!(all.per_run_cap, 17);
    assert_eq!(all.project_id, legacy.project_id);
    fx.teardown().await;
}
