#![allow(dead_code)]

#[path = "identity/fixtures.rs"]
mod identity_fixture;
#[path = "harness/rust_slice.rs"]
mod rust_slice;
#[path = "harness/script.rs"]
mod script;
#[path = "harness/swift_reference.rs"]
mod swift_reference;

use checklist_difftest::invocation::Comparison;
use serde_json::{Value, json};
use std::{
    env, fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, path::Path, time::Duration,
};

const FIXTURE: &str = include_str!("harness/owner-switch.json");

#[tokio::test]
#[ignore = "requires the fixed Swift reference workspace and a disposable PostgreSQL 19 instance"]
async fn compare_reference() {
    let count: usize = env::var("CHECKLIST_DIFF_ARG_COUNT")
        .expect("use compare")
        .parse()
        .expect("argument count");
    assert!([7, 9].contains(&count), "invalid comparison argument count");
    let args = (0..count)
        .map(|i| env::var(format!("CHECKLIST_DIFF_ARG_{i}")).expect("comparison argument"));
    let invocation = Comparison::parse(args).expect("comparison arguments");
    assert_eq!(invocation.suite, "2D", "no runner registered for suite");
    assert!(
        invocation
            .case
            .as_deref()
            .is_none_or(|name| name == "owner-switch"),
        "no such fixture case"
    );
    let fixture = script::Fixture::parse(FIXTURE).expect("2D fixture");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("checkout");
    let mut output: Box<dyn Write> = if invocation.evidence == Path::new("-") {
        Box::new(std::io::stdout())
    } else {
        Box::new(evidence_file(workspace, &invocation.evidence))
    };

    let mut evidence = json!({"suite":"2D","case":"owner-switch","fixture_sha256":script::sha256(FIXTURE.as_bytes()),
        "target":"3A0 signed HTTP slice", "failure_seed":"owner-switch-v1",
        "transport_assertions":{"worker_denied":{"swift":"domain error; no new project events", "rust":"unknown receipt at pre-admission; fresh command ID absent; no new project events"},
            "owner_save":{"swift":"in-process domain result and canonical SQLite receipt", "rust":"signed HTTP result and canonical PostgreSQL receipt"}}});
    let result = tokio::time::timeout(
        Duration::from_secs(1400),
        paired(workspace, &invocation, &fixture, &mut evidence),
    )
    .await;
    let error = match result {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error),
        Err(_) => Some("2D comparison deadline expired".into()),
    };
    evidence["outcome"] = json!(if error.is_none() { "passed" } else { "failed" });
    if let Some(ref error) = error {
        evidence["failure"] = json!(error);
    }
    serde_json::to_writer_pretty(&mut output, &evidence).expect("write sanitized evidence");
    output.write_all(b"\n").expect("finish evidence");
    drop(output);
    assert!(error.is_none(), "{}", error.unwrap_or_default());
}

fn evidence_file(workspace: &Path, path: &Path) -> std::fs::File {
    let evidence_parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let allowed = workspace
        .join(".local/server/reports")
        .canonicalize()
        .expect("owned report directory");
    assert!(
        evidence_parent
            .canonicalize()
            .is_ok_and(|parent| parent == allowed),
        "write evidence into the owned .local/server/reports directory"
    );
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .expect("evidence filename");
    assert!(
        name.starts_with("2D-") && name.ends_with(".json"),
        "use an owned 2D evidence name"
    );
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .expect("new owned evidence file")
}

async fn paired(
    workspace: &Path,
    invocation: &Comparison,
    fixture: &script::Fixture,
    evidence: &mut Value,
) -> Result<(), String> {
    let checkout = workspace.to_owned();
    let (swift, swift_metadata, swift_window) =
        tokio::task::spawn_blocking(move || swift_reference::run(&checkout, FIXTURE))
            .await
            .map_err(|_| "Swift reference runner failed")??;
    evidence["swift"] = swift_metadata;
    let swift_steps = swift["steps"]
        .as_array()
        .filter(|steps| steps.len() == fixture.steps.len())
        .ok_or("Swift reference returned the wrong number of steps")?;
    let rust = rust_slice::RustSlice::start(invocation.rust_listener).await?;
    evidence["rust"] = rust.metadata();
    let mut left_state = fixture.bindings();
    left_state.bind("project", &swift["project_id"])?;
    let mut right_state = fixture.bindings();
    right_state.bind("project", &json!(rust.project()))?;
    evidence["steps"] = json!([]);
    let mut swift_time = 0;
    let mut rust_time = 0;
    for (step, observed) in fixture.steps.iter().zip(swift_steps) {
        let role = &fixture.roles[&step.caller];
        if observed["id"] != step.id {
            return Err(format!("{} Swift returned a different step", step.id));
        }
        let swift_reply = &observed["result"];
        let rust_started = script::epoch_seconds();
        let rust_reply = rust
            .invoke(role, &step.method, right_state.expand(&step.parameters)?)
            .await
            .map_err(|error| format!("{} Rust: {error}", step.id))?;
        script::check_event_times(swift_reply, swift_window, &mut swift_time)
            .map_err(|error| format!("{} Swift: {error}", step.id))?;
        script::check_event_times(
            &rust_reply,
            [rust_started, script::epoch_seconds()],
            &mut rust_time,
        )
        .map_err(|error| format!("{} Rust: {error}", step.id))?;
        let left = left_state.normalize(step, swift_reply, "Swift")?;
        let right = right_state.normalize(step, &rust_reply, "Rust")?;
        if let Some(path) = script::difference(&left, &right) {
            return Err(format!(
                "{} first differing field {path}, Swift code {}, Rust code {}",
                step.id,
                script::outcome_code(&left),
                script::outcome_code(&right)
            ));
        }
        step.check(&left, "paired")?;
        evidence["steps"].as_array_mut().expect("steps array").push(json!({"id":step.id,"role":role,
            "method":step.method,"result":left,"swift_ids":left_state.receipt(step),"rust_ids":right_state.receipt(step)}));
    }
    Ok(())
}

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
