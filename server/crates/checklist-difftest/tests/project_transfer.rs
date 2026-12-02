//! 3Hc PostgreSQL component observations paired with the Swift reference.

#[allow(dead_code, reason = "Shared identity fixture serves multiple gates.")]
#[path = "identity/fixtures.rs"]
mod identity_fixture;

#[path = "project_transfer/scenarios.rs"]
mod scenarios;

#[path = "project_transfer/scope.rs"]
mod scope;

#[tokio::test]
async fn project_transfer_matches_reference() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/3Hc/scenarios.json")).unwrap();
    let actual = scenarios::run().await;
    assert_eq!(actual, expected);
    println!("3Hc {actual}");
}

#[tokio::test]
async fn project_transfer_stage_and_worker_scope() {
    scope::run().await;
}
