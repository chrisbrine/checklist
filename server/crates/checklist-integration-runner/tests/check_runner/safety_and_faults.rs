//! Integration tests for account-vs-link fault isolation, per-run cap carry-over,
//! and 5-minute cursor overlap deduplication (`CL-747`).

use std::sync::Arc;

use checklist_integration_core::{
    FakeCredentialBehavior, FakeSourceConfig, IntegrationReasonCode, LinkCursorState,
    NormalizedExternalState,
};
use checklist_integration_runner::{
    CheckScope, CheckStartRequest, HandoffCollector, IntegrationCheckRunner, ItemProcessOutcome,
    LinkItemProcessor, RetrievedItemHandoff, RunnerError, RunnerFuture, start_or_join_check,
};
use checklist_store_integrations::{
    CheckRunState, CheckRunTrigger, ConnectionState, ExternalItemDisposition, ExternalItemIdentity,
    IntegrationStore, LinkHealthState, RecordSkippedItemInput,
};
use time::{Duration as TimeDuration, OffsetDateTime};

use crate::support::{
    TestHarness,
    sources::{build_registry, mock_item, mock_scope, valid_token_behavior},
};

fn fault_source_config(t0: OffsetDateTime) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials.insert(
        "tok_bad_account".into(),
        FakeCredentialBehavior::Rejected {
            message: "bad token".into(),
        },
    );
    cfg.credentials
        .insert("tok_good_account".into(), valid_token_behavior("good-bot"));
    cfg.scopes.push(mock_scope("acme/bad-auth-repo"));
    cfg.scopes.push(mock_scope("acme/healthy-sibling"));
    cfg.items.insert(
        "acme/healthy-sibling".into(),
        vec![
            mock_item(
                "acme/healthy-sibling",
                "501",
                NormalizedExternalState::Open,
                t0,
            ),
            mock_item(
                "acme/healthy-sibling",
                "502",
                NormalizedExternalState::Open,
                t0,
            ),
        ],
    );
    cfg
}

#[checklist_test_pg::integration_test]
async fn fault_isolation_marks_account_vs_link_health_accurately_and_continues() {
    let fx = TestHarness::start(build_registry(fault_source_config(
        OffsetDateTime::now_utc(),
    )))
    .await;
    let bad_conn = fx
        .create_encrypted_connection("tok_bad_account", "bad-bot")
        .await;
    let good_conn = fx
        .create_encrypted_connection("tok_good_account", "good-bot")
        .await;
    let link_bad_auth = fx
        .create_link(&bad_conn, "proj-alpha", "acme/bad-auth-repo", 25)
        .await;
    let link_missing = fx
        .create_link(&good_conn, "proj-alpha", "acme/deleted-repo", 25)
        .await;
    let link_healthy = fx
        .create_link(&good_conn, "proj-beta", "acme/healthy-sibling", 25)
        .await;

    let accepted = fx.admit_owner_global_check().await;
    let collector = Arc::new(HandoffCollector::new());
    let runner = fx.open_runner(collector.clone());
    let finished = runner.execute_run(&accepted.run_id).await.expect("run");
    assert_eq!(finished.state, CheckRunState::Succeeded);
    assert_eq!(finished.counts.failed, 2);
    assert_eq!(finished.counts.new, 2);
    assert_eq!(collector.len(), 2);

    assert_fault_health_separation(
        &fx,
        (&bad_conn, &good_conn),
        (&link_bad_auth, &link_missing, &link_healthy),
    )
    .await;
    fx.teardown().await;
}

async fn assert_fault_health_separation(
    fx: &TestHarness,
    (bad_conn, good_conn): (&str, &str),
    (link_bad_auth, link_missing, link_healthy): (&str, &str, &str),
) {
    let bad_c = fx.store.get_connection(bad_conn).await.unwrap();
    assert_eq!(bad_c.state, ConnectionState::NeedsAttention);
    assert_eq!(
        bad_c.reason_code,
        Some(IntegrationReasonCode::CredentialRejected)
    );
    let good_c = fx.store.get_connection(good_conn).await.unwrap();
    assert_eq!(good_c.state, ConnectionState::Active);

    assert_eq!(
        fx.store.get_link(link_bad_auth).await.unwrap().health_state,
        LinkHealthState::Healthy
    );
    let missing = fx.store.get_link(link_missing).await.unwrap();
    assert_eq!(missing.health_state, LinkHealthState::NeedsAttention);
    assert_eq!(
        missing.last_error_code,
        Some(IntegrationReasonCode::ScopeNotFound)
    );
    assert_eq!(
        fx.store.get_link(link_healthy).await.unwrap().health_state,
        LinkHealthState::Healthy
    );
}

struct RecordingProcessor {
    store: IntegrationStore,
}

impl LinkItemProcessor for RecordingProcessor {
    fn handle_item<'a>(
        &'a self,
        handoff: RetrievedItemHandoff,
    ) -> RunnerFuture<'a, Result<ItemProcessOutcome, RunnerError>> {
        Box::pin(async move {
            self.store
                .record_skipped_item(&RecordSkippedItemInput {
                    identity: ExternalItemIdentity {
                        provider_id: handoff.link.provider_id.clone(),
                        host: handoff.link.host.clone(),
                        external_scope: handoff.link.external_scope.clone(),
                        external_id: handoff.item.external_id.clone(),
                        regression_generation: 0,
                    },
                    external_key: handoff.item.external_key.clone(),
                    short_ref: handoff.item.short_ref.clone(),
                    url: handoff.item.url.clone(),
                    project_id: handoff.link.project_id.clone(),
                    link_id: Some(handoff.link.id.clone()),
                    disposition: ExternalItemDisposition::SkippedOnlyNew,
                    normalized_state: handoff.item.normalized_state,
                    state_label: handoff.item.state_label.clone(),
                    visibility: handoff.item.visibility,
                    counts: None,
                    last_external_updated_at: Some(handoff.item.updated_at),
                    observed_at: OffsetDateTime::now_utc(),
                    content_sha256: [9_u8; 32],
                })
                .await?;
            Ok(ItemProcessOutcome::New)
        })
    }
}

fn cap_overlap_config(cursor_ts: OffsetDateTime) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_cap_ok".into(), valid_token_behavior("cap-bot"));
    cfg.scopes.push(mock_scope("acme/cap-repo"));
    cfg.items.insert(
        "acme/cap-repo".into(),
        vec![
            mock_item(
                "acme/cap-repo",
                "1",
                NormalizedExternalState::Open,
                cursor_ts - TimeDuration::minutes(4),
            ),
            mock_item(
                "acme/cap-repo",
                "2",
                NormalizedExternalState::Open,
                cursor_ts,
            ),
            mock_item(
                "acme/cap-repo",
                "3",
                NormalizedExternalState::Open,
                cursor_ts + TimeDuration::minutes(1),
            ),
        ],
    );
    cfg
}

#[checklist_test_pg::integration_test]
async fn per_run_cap_carries_over_and_five_minute_cursor_overlap_deduplicates() {
    let cursor_ts = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
    let fx = TestHarness::start(build_registry(cap_overlap_config(cursor_ts))).await;
    let conn_id = fx
        .create_encrypted_connection("tok_cap_ok", "cap-bot")
        .await;
    let link_id = fx
        .create_link(&conn_id, "proj-alpha", "acme/cap-repo", 2)
        .await;
    fx.store
        .update_link_cursor(
            &link_id,
            &LinkCursorState {
                since_timestamp: Some(cursor_ts),
                opaque_cursor: None,
                etag: None,
            },
            None,
            false,
        )
        .await
        .expect("seed cursor");

    let runner = fx.open_runner(Arc::new(RecordingProcessor {
        store: fx.store.clone(),
    }));

    let res1 = run_project_check(&fx, &runner, "proj-alpha").await;
    assert_eq!((res1.counts.new, res1.counts.carried_over), (2, 1));
    assert_link_cursor_ts(&fx, &link_id, cursor_ts).await;

    let res2 = run_project_check(&fx, &runner, "proj-alpha").await;
    assert_eq!(
        (
            res2.counts.new,
            res2.counts.skipped,
            res2.counts.carried_over
        ),
        (1, 2, 0)
    );
    assert_link_cursor_ts(&fx, &link_id, cursor_ts + TimeDuration::minutes(1)).await;
    fx.teardown().await;
}

async fn assert_link_cursor_ts(fx: &TestHarness, link_id: &str, expected: OffsetDateTime) {
    let link = fx.store.get_link(link_id).await.unwrap();
    assert_eq!(link.cursor_state.since_timestamp, Some(expected));
}

async fn run_project_check(
    fx: &TestHarness,
    runner: &IntegrationCheckRunner,
    project_id: &str,
) -> checklist_store_integrations::CheckRunRecord {
    let op = fx
        .insert_observer_operation("agent:cap", Some(project_id))
        .await;
    let admitted = start_or_join_check(
        &fx.store,
        &CheckStartRequest {
            scope: CheckScope::Project(project_id.into()),
            trigger: CheckRunTrigger::Agent,
            triggered_by: "agent:cap".into(),
            observer_operation_id: Some(op),
        },
    )
    .await
    .unwrap();
    runner.execute_run(&admitted.run_id).await.unwrap()
}

#[checklist_test_pg::integration_test]
async fn page_limit_resumes_without_skipping_the_tail() {
    let (fx, link) = paged_link().await;
    let runner = fx
        .open_runner(Arc::new(RecordingProcessor {
            store: fx.store.clone(),
        }))
        .with_config(checklist_integration_runner::RunnerConfig {
            page_limit: 1,
            max_pages_per_link: 2,
            ..Default::default()
        });
    let first = run_project_check(&fx, &runner, "proj-alpha").await;
    assert_eq!((first.counts.new, first.counts.carried_over), (2, 1));
    let paused = fx.store.get_link(&link).await.unwrap().cursor_state;
    assert!(
        paused.opaque_cursor.is_some() && paused.since_timestamp.is_none() && paused.etag.is_none()
    );
    let last = run_project_check(&fx, &runner, "proj-alpha").await;
    assert_eq!((last.counts.new, last.counts.carried_over), (1, 0));
    let finished = fx.store.get_link(&link).await.unwrap().cursor_state;
    assert!(finished.opaque_cursor.is_none() && finished.since_timestamp.is_some());
    fx.teardown().await;
}

struct FailFlush;

impl LinkItemProcessor for FailFlush {
    fn handle_item<'a>(
        &'a self,
        _: RetrievedItemHandoff,
    ) -> RunnerFuture<'a, Result<ItemProcessOutcome, RunnerError>> {
        Box::pin(async { Ok(ItemProcessOutcome::New) })
    }
    fn finish_run<'a>(&'a self, _: &'a str) -> RunnerFuture<'a, Result<(), RunnerError>> {
        Box::pin(async { Err(RunnerError::Aborted("fixture".into())) })
    }
}

#[checklist_test_pg::integration_test]
async fn failed_activity_flush_preserves_cursor_and_completed_counts() {
    let (fx, link) = paged_link().await;
    let run = fx.admit_owner_global_check().await;
    assert!(
        fx.open_runner(Arc::new(FailFlush))
            .execute_run(&run.run_id)
            .await
            .is_err()
    );
    let result = fx.store.get_check_run(&run.run_id).await.unwrap();
    assert_eq!(result.state, CheckRunState::Failed);
    assert_eq!(result.counts.new, 3);
    assert!(
        fx.store
            .get_link(&link)
            .await
            .unwrap()
            .cursor_state
            .since_timestamp
            .is_none()
    );
    fx.teardown().await;
}

async fn paged_link() -> (TestHarness, String) {
    let fx = TestHarness::start(build_registry(
        cap_overlap_config(OffsetDateTime::now_utc()),
    ))
    .await;
    let conn = fx.create_encrypted_connection("tok_cap_ok", "bot").await;
    let link = fx
        .create_link(&conn, "proj-alpha", "acme/cap-repo", 25)
        .await;
    (fx, link)
}
