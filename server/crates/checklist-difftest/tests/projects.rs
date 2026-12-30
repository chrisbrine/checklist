//! Package 3A's PostgreSQL and two-sided differential gate.
#[path = "projects/epic_reference_lifecycle.rs"]
mod epic_reference_lifecycle;
#[path = "projects/epic_reference_trigger.rs"]
mod epic_reference_trigger;
#[path = "projects/migration_070272.rs"]
mod migration_070272;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "projects/scenarios.rs"]
mod scenarios;
use checklist_test_pg::pg_test;

#[pg_test]
async fn taxonomy_contract() {
    scenarios::taxonomy_contract::check().await;
}

#[pg_test]
async fn project_schema_settings() {
    scenarios::project_schema::settings().await;
}

#[pg_test]
async fn project_schema_policy() {
    scenarios::project_schema::policy().await;
}

const CASES: &[(&str, &str)] = &[
    ("epic-proof", include_str!("../fixtures/3A/epic-proof.json")),
    (
        "epic-concurrent-reference",
        include_str!("../fixtures/3A/epic-concurrent-reference.json"),
    ),
    (
        "search-overview",
        include_str!("../fixtures/3A/search-overview.json"),
    ),
    (
        "localized-counts",
        include_str!("../fixtures/3A/localized-counts.json"),
    ),
    (
        "queue-ready",
        include_str!("../fixtures/3A/queue-ready.json"),
    ),
    (
        "taxonomy-remap",
        include_str!("../fixtures/3A/taxonomy-remap.json"),
    ),
    ("bulk-undo", include_str!("../fixtures/3A/bulk-undo.json")),
    (
        "active-facets",
        include_str!("../fixtures/3A/active-facets.json"),
    ),
    (
        "epic-oversized",
        include_str!("../fixtures/3A/epic-oversized.json"),
    ),
    (
        "scale-history",
        include_str!("../fixtures/3A/scale-history.json"),
    ),
    ("guards", include_str!("../fixtures/3A/guards.json")),
    (
        "reads-and-import",
        include_str!("../fixtures/3A/reads-and-import.json"),
    ),
    (
        "worker-authority",
        include_str!("../fixtures/3A/worker-authority.json"),
    ),
];

macro_rules! postgres_case {
    ($test:ident,$n:literal) => {
        #[tokio::test]
        async fn $test() {
    if !checklist_test_pg::has_disposable_db(module_path!()) {
        return;
    }
            let (name, script) = CASES[$n];
            let start = std::time::Instant::now();
            scenarios::run(name, script).await;
            println!("3A PostgreSQL {name}: {:?} passed", start.elapsed());
        }
    };
}

postgres_case!(epic_proof, 0);
postgres_case!(epic_concurrent_reference, 1);
postgres_case!(search_overview, 2);
postgres_case!(localized_counts, 3);
postgres_case!(queue_ready, 4);
postgres_case!(taxonomy_remap, 5);
postgres_case!(bulk_undo, 6);
postgres_case!(active_facets, 7);
postgres_case!(epic_oversized, 8);
postgres_case!(scale_history, 9);
postgres_case!(guards, 10);
postgres_case!(reads_and_import, 11);
postgres_case!(worker_authority, 12);

#[test]
fn paired_gate_expects_rust_key_lookup_details() {
    let (_, script) = CASES[11];
    let swift = serde_json::json!({"code":"NOT_FOUND","details":{}});
    assert_eq!(
        scenarios::paired_expectation(script, "foreign-policy-task", &swift),
        serde_json::json!({"code":"NOT_FOUND","details":{"field":"task_id"}})
    );
    let same = serde_json::json!({"code":"IDENTITY_CONFLICT","details":{}});
    assert_eq!(
        scenarios::paired_expectation(script, "edge-id-conflict", &same),
        same
    );
}

#[checklist_test_pg::pg_test]
async fn authority_and_conditionals() {
    scenarios::authority_and_conditionals().await;
}

#[checklist_test_pg::pg_test]
#[ignore = "scale measurement on disposable PostgreSQL"]
async fn measure_project_writes() {
    scenarios::measure_project_writes().await;
}

#[checklist_test_pg::pg_test]
async fn epic_delete_resets_event_cursor() {
    scenarios::epic_delete_resets_event_cursor().await;
}

#[checklist_test_pg::pg_test]
async fn event_page_boundaries() {
    scenarios::event_page_boundaries().await;
}

#[checklist_test_pg::pg_test]
async fn remap_boundaries() {
    scenarios::remap_boundaries().await;
}

#[checklist_test_pg::pg_test]
async fn triage_member_ordering() {
    scenarios::triage_member_ordering().await;
}

#[checklist_test_pg::pg_test]
async fn ticket_contract_create() {
    scenarios::ticket_contract::capture().await;
}

#[checklist_test_pg::pg_test]
async fn ticket_contract_saved_view() {
    scenarios::ticket_contract::saved_view().await;
}

#[checklist_test_pg::pg_test]
async fn ticket_contract_key_lookup_refusals() {
    scenarios::ticket_contract::key_lookup_refusals().await;
}

#[checklist_test_pg::pg_test]
async fn epic_reference_trigger_parity_and_edge_cases() {
    epic_reference_trigger::parity_and_edge_cases().await;
}

#[checklist_test_pg::pg_test]
async fn epic_reference_trigger_reduces_update_churn() {
    epic_reference_trigger::reduces_update_churn().await;
}

#[checklist_test_pg::pg_test]
async fn epic_reference_lifecycle_columns_leave_every_reference_indexed() {
    epic_reference_lifecycle::lifecycle_columns_leave_every_reference_indexed().await;
}

#[checklist_test_pg::pg_test]
async fn epic_reference_closing_a_ticket_skips_its_objects_index() {
    epic_reference_lifecycle::closing_a_ticket_skips_its_objects_index().await;
}

#[checklist_test_pg::pg_test]
async fn epic_reference_hold_fence_reads_only_covered_objects() {
    epic_reference_lifecycle::hold_fence_reads_only_covered_objects().await;
}

#[checklist_test_pg::pg_test]
async fn epic_reference_policy_save_rewrites_only_changed_retain_until() {
    epic_reference_lifecycle::policy_save_rewrites_only_changed_retain_until().await;
}

#[checklist_test_pg::pg_test]
async fn migration_070272_forward_upgrade_indexes_and_backfills() {
    migration_070272::forward_upgrade_indexes_and_backfills().await;
}

#[checklist_test_pg::pg_test]
async fn migration_070272_status_reason_trigger_sync_clear_and_epic_masking() {
    migration_070272::status_reason_trigger_sync_clear_and_epic_masking().await;
}

#[checklist_test_pg::pg_test]
async fn migration_070272_object_byte_counters_parity() {
    migration_070272::object_byte_counters_parity().await;
}

#[checklist_test_pg::pg_test]
async fn migration_070272_epic_refs_value_vs_key_split() {
    migration_070272::epic_refs_value_vs_key_split().await;
}
