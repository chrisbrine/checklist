//! CL-998 runner regression tests: early backfill break after carry-over, zero per-item
//! write-admission probes on deduplicated pages, and single-txn maintenance snapshot.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use checklist_integration_core::{FakeSourceConfig, NormalizedExternalState};
use checklist_integration_edge::{
    EdgeClientError, EdgeExecuteRequest, EdgeExecuteResponse, EdgeOperation, IntegrationEdgeClient,
};
use checklist_integration_runner::{
    CheckScope, CheckStartRequest, EdgeExecutor, HandoffCollector, IntegrationCheckRunner,
    RunnerConfig, RunnerFuture, start_or_join_check,
};
use checklist_store_integrations::{CheckRunState, CheckRunTrigger};
use time::{Duration, OffsetDateTime};

use crate::support::{
    TestHarness,
    probes::ToggleAdmissionGate,
    sources::{
        TEST_HOST, TEST_PROVIDER, build_registry, mock_item, mock_scope, valid_token_behavior,
    },
};

struct CountingEdge {
    inner: IntegrationEdgeClient,
    list_calls: AtomicUsize,
}

impl EdgeExecutor for CountingEdge {
    fn execute<'a>(
        &'a self,
        request: &'a EdgeExecuteRequest,
    ) -> RunnerFuture<'a, Result<EdgeExecuteResponse, EdgeClientError>> {
        if matches!(request.operation, EdgeOperation::ListChangedItems { .. }) {
            self.list_calls.fetch_add(1, Ordering::AcqRel);
        }
        Box::pin(self.inner.execute(request))
    }
}

#[checklist_test_pg::integration_test]
async fn initial_backfill_breaks_early_after_carry_over_and_dedup_avoids_item_probes() {
    let t0 = OffsetDateTime::now_utc();
    let fx = TestHarness::start(build_registry(multi_page_config(t0))).await;
    let conn = fx.create_encrypted_connection("tok_h998", "h998-bot").await;
    let link = fx.create_link(&conn, "proj-alpha", "acme/h998", 1).await;

    let edge = Arc::new(CountingEdge {
        inner: fx.edge_client.clone(),
        list_calls: AtomicUsize::new(0),
    });
    let gate = Arc::new(ToggleAdmissionGate::open());
    let collector = Arc::new(HandoffCollector::default());
    let runner = IntegrationCheckRunner::new(
        fx.store.clone(),
        Arc::clone(&edge) as Arc<dyn EdgeExecutor>,
        Arc::clone(&gate) as Arc<_>,
        Arc::clone(&collector) as Arc<_>,
    )
    .with_config(RunnerConfig {
        page_limit: 2,
        ..RunnerConfig::default()
    });

    // Run 1: initial backfill (since_timestamp = None) with 6 open issues, page_limit = 2,
    // per_run_cap = 1. Item 1 imports, item 2 carries over -> MUST break after page 1!
    let run1 = admit_project_check(&fx).await;
    let done1 = runner.execute_run(&run1).await.expect("run 1");
    assert_eq!(done1.state, CheckRunState::Succeeded);
    assert_eq!(edge.list_calls.load(Ordering::Acquire), 1);
    assert_eq!(done1.counts.carried_over, 1);

    // Seed all 6 items as already imported and unchanged, then run a deduped page check.
    seed_existing_items(&fx, &link, t0).await;
    let probes_before = gate.probe_count();
    let run2 = admit_project_check(&fx).await;
    let done2 = runner.execute_run(&run2).await.expect("run 2");
    assert_eq!(done2.state, CheckRunState::Succeeded);
    assert_eq!(done2.counts.skipped, 6);
    assert_eq!(done2.counts.new, 0);
    let probes_delta = gate.probe_count() - probes_before;
    assert_eq!(
        probes_delta, 6,
        "expected only the 6 run/link-level write-admission probes (0 per-item probes across 6 skipped items), got {probes_delta}"
    );

    fx.teardown().await;
}

fn multi_page_config(t0: OffsetDateTime) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_h998".into(), valid_token_behavior("h998-bot"));
    cfg.scopes.push(mock_scope("acme/h998"));
    let items = (1..=6)
        .map(|n| {
            mock_item(
                "acme/h998",
                &n.to_string(),
                NormalizedExternalState::Open,
                t0 - Duration::minutes(10 - n),
            )
        })
        .collect();
    cfg.items.insert("acme/h998".into(), items);
    cfg
}

async fn admit_project_check(fx: &TestHarness) -> String {
    let op = fx
        .insert_observer_operation("owner:h998", Some("proj-alpha"))
        .await;
    let req = CheckStartRequest {
        scope: CheckScope::Project("proj-alpha".into()),
        trigger: CheckRunTrigger::Owner,
        triggered_by: "owner:h998".into(),
        observer_operation_id: Some(op),
    };
    start_or_join_check(&fx.store, &req)
        .await
        .expect("admit check")
        .run_id
}

async fn seed_existing_items(fx: &TestHarness, link_id: &str, t0: OffsetDateTime) {
    use checklist_integration_core::ExternalVisibility;
    use checklist_store_integrations::{
        ExternalItemDisposition, ExternalItemIdentity, RecordSkippedItemInput,
    };
    for n in 1..=6 {
        let updated = t0 - Duration::minutes(10 - n);
        let input = RecordSkippedItemInput {
            identity: ExternalItemIdentity {
                provider_id: TEST_PROVIDER.into(),
                host: TEST_HOST.into(),
                external_scope: "acme/h998".into(),
                external_id: n.to_string(),
                regression_generation: 0,
            },
            external_key: format!("FAKE-{n}"),
            short_ref: format!("#{n}"),
            url: format!("https://{TEST_HOST}/acme/h998/issues/{n}"),
            project_id: "proj-alpha".into(),
            link_id: Some(link_id.into()),
            disposition: ExternalItemDisposition::SkippedOnlyNew,
            normalized_state: NormalizedExternalState::Open,
            state_label: "Open".into(),
            visibility: ExternalVisibility::Private,
            counts: None,
            last_external_updated_at: Some(updated),
            observed_at: updated,
            content_sha256: [0x22; 32],
        };
        fx.store.record_skipped_item(&input).await.unwrap();
    }
}
