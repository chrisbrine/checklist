//! Package 3Ga: signed HTTP and PostgreSQL media authoring checks.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "media_authoring/scenarios.rs"]
mod scenarios;

const SCOPED: &str = include_str!("../fixtures/3Ga/scoped-authoring.json");

#[tokio::test]
async fn scoped_authoring() {
    let trace = scenarios::run(SCOPED).await;
    println!(
        "3Ga trace SHA-256 {}",
        checklist_domain::media_authoring::sha256(&serde_json::to_vec(&trace).unwrap())
    );
}

#[tokio::test]
async fn publication_head_storage() {
    scenarios::manifest_and_authority().await;
}
