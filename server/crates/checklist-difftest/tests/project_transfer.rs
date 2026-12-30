//! 3Hc PostgreSQL component observations paired with the Swift reference.

pub use checklist_difftest_support::identity as identity_fixture;

#[path = "project_transfer/scenarios.rs"]
mod scenarios;

#[path = "project_transfer/scope.rs"]
mod scope;

#[checklist_test_pg::pg_test]
async fn project_transfer_matches_reference() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/3Hc/scenarios.json")).unwrap();
    let actual = scenarios::run().await;
    assert_eq!(actual, expected);
    println!("3Hc {actual}");
}

#[checklist_test_pg::pg_test]
async fn project_transfer_stage_and_worker_scope() {
    scope::run().await;
}

#[path = "backup_attention_parity/mod.rs"]
mod suite_backup_attention_parity;
#[path = "project_transfer/storage_catalog_settlement.rs"]
mod suite_storage_catalog_settlement;
#[path = "project_transfer/storage_incomplete_retirement.rs"]
mod suite_storage_incomplete_retirement;
#[path = "storage_projection_parity/mod.rs"]
mod suite_storage_projection_parity;
#[path = "project_transfer/pass40_cl869.rs"]
mod suite_pass40_cl869;
