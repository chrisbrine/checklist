#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "harness/rust_slice.rs"]
mod rust_slice;
#[path = "harness/script.rs"]
mod script;

use checklist_difftest::invocation::Comparison;
use serde_json::{Value, json};
use std::time::Duration;

const FIXTURE: &str = include_str!("harness/owner-switch.json");

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19; one-sided component check only"]
async fn rust_signed_settings_round_trip() {
    tokio::time::timeout(Duration::from_secs(45), async {
        let fixture = script::Fixture::parse(FIXTURE).unwrap();
        let rust = rust_slice::RustSlice::start("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut state = fixture.bindings();
        state.bind("project", &json!(rust.project())).unwrap();
        for step in &fixture.steps {
            let parameters = state.expand(&step.parameters).unwrap();
            let reply = rust
                .invoke(&fixture.roles[&step.caller], &step.method, parameters)
                .await
                .unwrap_or_else(|error| panic!("{}: {error}", step.id));
            step.check(&state.normalize(step, &reply, "Rust").unwrap(), "Rust")
                .unwrap();
        }
    })
    .await
    .expect("Rust settings fixture deadline");
}

#[test]
fn fixture_is_closed_and_ordered() {
    let fixture = script::Fixture::parse(FIXTURE).unwrap();
    assert_eq!(fixture.steps.len(), 7);
    let mut malformed: Value = serde_json::from_str(FIXTURE).unwrap();
    malformed["steps"][1]["id"] = malformed["steps"][0]["id"].clone();
    assert!(script::Fixture::parse(&malformed.to_string()).is_err());
    malformed["steps"][1]["id"] = json!("second");
    malformed["steps"][1]["barrier"] = json!("unregistered");
    assert!(script::Fixture::parse(&malformed.to_string()).is_err());
}

#[test]
fn binding_checks_reference_and_rejects_duplicate_identity() {
    let fixture = script::Fixture::parse(FIXTURE).unwrap();
    let mut bindings = fixture.bindings();
    let id = json!(uuid::Uuid::new_v4());
    bindings.bind("disable_settings", &id).unwrap();
    assert!(bindings.bind("disable_policy", &id).is_err());
    assert!(
        bindings
            .bind("disable_settings", &json!(uuid::Uuid::new_v4()))
            .is_err()
    );
    let unscripted = json!({"note":id});
    assert_eq!(bindings.expand(&unscripted).unwrap(), unscripted);
    assert_eq!(
        bindings
            .expand(&json!({"id":{"$ref":"disable_settings"}}))
            .unwrap()["id"],
        id
    );
}

#[test]
fn regression_rejects_raw_reference_objects() {
    let fixture = script::Fixture::parse(FIXTURE).unwrap();
    let step = &fixture.steps[0];
    let mut bindings = fixture.bindings();
    bindings.bind("project", &json!("created-project")).unwrap();
    let reply = json!({
        "id":"created-project", "revision":1, "settings_revision":1, "policy_revision":1,
        "agent_rule_changes":"allowed"
    });
    step.check(&bindings.normalize(step, &reply, "Rust").unwrap(), "Rust")
        .unwrap();

    let mut forged = reply.clone();
    forged["id"] = json!({"$ref":"project"});
    let error = bindings.normalize(step, &forged, "Rust").unwrap_err();
    assert!(error.contains("first differing field /id,"), "{error}");

    forged["id"] = json!("other-project");
    let error = bindings.normalize(step, &forged, "Rust").unwrap_err();
    assert!(error.contains("first differing field /id,"), "{error}");

    forged = reply;
    forged["extra"] = json!([{"$ref":"project","other":true}]);
    let error = bindings.normalize(step, &forged, "Rust").unwrap_err();
    assert!(error.contains("first differing field /extra/0,"), "{error}");
}

#[test]
fn comparison_distinguishes_order_missing_null_and_revisions() {
    assert_eq!(
        script::difference(&json!({"responses":[1,2]}), &json!({"responses":[2,1]})).as_deref(),
        Some("/responses/0")
    );
    assert_eq!(
        script::difference(&json!({"revision":1}), &json!({"revision":2})).as_deref(),
        Some("/revision")
    );
    assert_eq!(
        script::difference(&json!({"settings":null}), &json!({})).as_deref(),
        Some("/settings")
    );
}

#[test]
fn refuses_non_fixture_origin() {
    let invocation = |origin| {
        Comparison::parse(
            [
                "compare",
                "--suite",
                "2D",
                "--rust-url",
                origin,
                "--evidence",
                "2D-test.json",
            ]
            .map(String::from),
        )
    };
    assert!(invocation("http://127.0.0.1:1234/mcp").is_err());
    assert!(invocation("http://192.168.0.1:1234").is_err());
    assert!(invocation("http://127.0.0.1:0").is_ok());
}
