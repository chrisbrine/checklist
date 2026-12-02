//! Package 3Ha. Drive signed commands against a disposable PostgreSQL store.

#[allow(dead_code, reason = "Shared identity fixture serves multiple gates.")]
#[path = "identity/fixtures.rs"]
mod identity_fixture;

#[path = "retention_records/scenarios.rs"]
mod scenarios;

#[tokio::test]
async fn retention_component_and_swift_cases() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/3Ha/scenarios.json")).unwrap();
    let actual = scenarios::run().await;
    assert_eq!(actual, expected);
    println!("3Ha {actual}");
}
