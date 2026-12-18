use super::*;
use serde_json::json;

// Host double. The concrete bindings live in a test fixture only.
fn registry() -> Value {
    json!({
        "schemaVersion":1, "revision":"2026-12-18.1",
        "profiles":{
            "full":["codex.primary","codex.secondary","claude.primary","gemini.primary"],
            "mini":["codex.primary","claude.primary"], "small":["claude.primary","gemini.primary"]
        },
        "roles":{
            "codex.primary":{"driverKind":"codex","model":"gpt-6.3-astra","effortOption":"reasoningEffort"},
            "codex.secondary":{"driverKind":"codex","model":"gpt-6.2-sol","effortOption":"reasoningEffort"},
            "claude.primary":{"driverKind":"claudeAgent","model":"claude-opus-5-5","effortOption":"effort"},
            "gemini.primary":{"driverKind":"antigravity","model":"gemini-4-neon","effortOption":"thought_level"}
        }
    })
}

fn resolve(catalog: &Value, profile: &str) -> Value {
    let roles = catalog["profiles"][profile].as_array().unwrap();
    let members = roles
        .iter()
        .map(|role| {
            let mut row = catalog["roles"][role.as_str().unwrap()].clone();
            row["role"] = role.clone();
            row["providerInstanceId"] = row["driverKind"].clone();
            row["effort"] = json!("medium");
            row
        })
        .collect::<Vec<_>>();
    json!({"schemaVersion":1, "registryRevision":catalog["revision"], "profile":profile,
        "targetRevision":"a".repeat(64), "members":members, "warnings":[]})
}

#[test]
fn accepts_all_fleet_profiles_and_later_bindings() {
    let mut fleet = registry();
    for (profile, count) in [("full", 4), ("mini", 2), ("small", 2)] {
        assert_eq!(validate(&json!({"profile":profile})), Ok(false));
        let round = resolve(&fleet, profile);
        assert_eq!(validate(&round), Ok(true));
        assert_eq!(round["members"].as_array().unwrap().len(), count);
    }
    let pinned = resolve(&fleet, "mini");
    fleet["revision"] = json!("next");
    fleet["roles"]["codex.primary"]["model"] = json!("new-binding");
    let later = resolve(&fleet, "mini");
    assert_eq!(validate(&later), Ok(true));
    assert_eq!(later["members"][0]["model"], "new-binding");
    assert_eq!(pinned["members"][0]["model"], "gpt-6.3-astra");
    assert_eq!(pinned["registryRevision"], "2026-12-18.1");
}

#[test]
fn rejects_partial_or_substituted_panels_and_identity_claims() {
    let panel = resolve(&registry(), "full");
    for (path, value) in [
        ("/schemaVersion", json!(2)),
        ("/profile", json!("other")),
        ("/registryRevision", json!(" ")),
        ("/targetRevision", json!("main")),
        ("/members/1/model", panel["members"][0]["model"].clone()),
        ("/members/1/role", json!("codex.primary")),
        ("/members/2/driverKind", json!("codex")),
        ("/members/2/effortOption", json!("thought_level")),
        ("/members/0/effort", json!("high")),
        ("/members/2/providerInstanceId", json!("")),
        ("/members/3/model", Value::Null),
        ("/warnings", json!([{"error":"missing"}])),
    ] {
        let mut invalid = panel.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(validate(&invalid).is_err(), "{path}");
    }
    let mut short = panel;
    short["members"].as_array_mut().unwrap().pop();
    assert!(validate(&short).is_err());
    let mut forged = resolve(&registry(), "small");
    forged["members"][0]["session_id"] = json!("trusted");
    assert!(validate(&forged).is_err());
}
