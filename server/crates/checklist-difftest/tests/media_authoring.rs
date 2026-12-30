//! Package 3Ga: signed HTTP and PostgreSQL media authoring checks.

pub use checklist_difftest_support::identity as identity_fixture;
#[path = "media_authoring/scenarios.rs"]
mod scenarios;

const SCOPED: &str = include_str!("../fixtures/3Ga/scoped-authoring.json");

#[checklist_test_pg::pg_test]
async fn scoped_authoring() {
    let trace = scenarios::run(SCOPED).await;
    println!(
        "3Ga trace SHA-256 {}",
        checklist_domain::media_authoring::sha256(&serde_json::to_vec(&trace).unwrap())
    );
}

#[checklist_test_pg::pg_test]
async fn publication_head_storage() {
    scenarios::manifest_and_authority().await;
}

#[path = "media_authoring/media_example_read_parity.rs"]
mod suite_media_example_read_parity;
#[path = "media_authoring/media_projection_parity.rs"]
mod suite_media_projection_parity;
#[path = "media_authoring/media_schema_contract.rs"]
mod suite_media_schema_contract;
