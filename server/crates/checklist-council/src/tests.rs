use super::*;

fn snapshot() -> Value {
    json!({"profile":"mini","targetRevision":"a".repeat(64),"schemaVersion":1,
        "registryRevision":"first","members":[
            {"role":"codex.primary","driverKind":"codex","effortOption":"reasoningEffort",
             "model":"a","effort":"high","providerInstanceId":"one"},
            {"role":"claude.primary","driverKind":"claudeAgent","effortOption":"effort",
             "model":"b","effort":"high","providerInstanceId":"two"}
        ],"warnings":["check central mapping"]})
}

#[test]
fn request_transition_is_one_way_and_history_survives_new_round() {
    let ticket = json!({"acceptance_revision":2,"acceptance":[{"required_council":"mini"}]});
    let request = json!({"profile":"mini","effort":"high"});
    assert!(
        pin(
            &ticket,
            &Value::Null,
            &json!({"profile":"full"}),
            None,
            "r".into()
        )
        .is_err()
    );
    let pending = pin(&ticket, &Value::Null, &request, None, "pending".into()).unwrap();
    assert!(pending.get("round_id").is_none());
    let mut input = snapshot();
    let pinned = pin(&ticket, &pending, &input, None, "r".into()).unwrap();
    assert_eq!(pinned["request"], request);
    assert_eq!(pinned["round_id"], "r");
    assert_eq!(
        pin(&ticket, &pinned, &input, None, "x".into()).unwrap(),
        pinned
    );
    input["registryRevision"] = json!("later");
    input["members"][0]["model"] = json!("successor");
    assert!(pin(&ticket, &pinned, &input, None, "x".into()).is_err());
    assert!(pin(&ticket, &pinned, &input, Some(&json!("other")), "x".into()).is_err());
    let next = pin(&ticket, &pinned, &input, Some(&json!("r")), "s".into()).unwrap();
    assert_eq!(pinned["snapshot"], snapshot());
    assert_eq!(next["snapshot"], input);
    assert_eq!(next["supersedes"], "r");
}

#[test]
fn results_must_cover_the_frozen_revision_and_distinct_members() {
    let ticket = json!({"acceptance_revision":1});
    let round = pin(&ticket, &Value::Null, &snapshot(), None, "r".into()).unwrap();
    let evidence = json!({
        "source_capture":{"sha256":"a".repeat(64)},
        "artifact_refs":[{"artifact_id":"x","sha256":"1".repeat(64)}, {"artifact_id":"y","sha256":"2".repeat(64)}],
        "council":{"round_id":"r","results":[
            {"role":"codex.primary","outcome":"9/10","artifact_id":"x","sha256":"1".repeat(64)},
            {"role":"claude.primary","outcome":"8/10","artifact_id":"y","sha256":"2".repeat(64)}]}
    });
    assert_eq!(results(&ticket, &round, &evidence).unwrap().len(), 2);
    for (path, replacement) in [
        ("/source_capture/sha256", json!("b".repeat(64))),
        ("/council/round_id", json!("old")),
        ("/council/results", json!([])),
        ("/council/results/1/role", json!("codex.primary")),
        ("/council/results/1/outcome", json!("9/10\u{2028}revised")),
        ("/council/results/1/artifact_id", json!("x")),
        ("/artifact_refs", json!([])),
    ] {
        let mut bad = evidence.clone();
        *bad.pointer_mut(path).unwrap() = replacement;
        assert!(results(&ticket, &round, &bad).is_err(), "{path}");
    }
    let mut forged = evidence.clone();
    forged["council"]["results"][0]["session_id"] = json!("fake");
    assert!(results(&ticket, &round, &forged).is_err());
    assert!(results(&json!({"acceptance_revision":2}), &round, &evidence).is_err());
}
