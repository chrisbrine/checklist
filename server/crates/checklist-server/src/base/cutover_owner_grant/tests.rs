use super::*;
use serde_json::{Value, json};

fn input() -> Value {
    json!({
        "server_id": "0b897c58-1412-46a0-9d82-bc0dd41b7225",
        "incarnation": "d454c1ac-fb98-497c-9168-1ffe04e38396",
        "owner_principal": "cutover-owner",
        "owner_device": "cutover-device",
        "owner_generation": 1,
        "owner_key_fingerprint": "3a".repeat(32),
        "project_id": "project-e\u{301}",
        "approved_evidence": "4a".repeat(32),
    })
}

#[test]
fn plan_pins_the_exact_approved_evidence_and_project_bytes() {
    let bytes = serde_json::to_vec(&input()).unwrap();
    let digest = Digest::hash(&bytes).to_string();
    let plan = Plan::parse(&bytes, OsStr::new(&digest)).unwrap();
    assert_eq!(plan.approved_evidence.as_bytes(), [0x4a; 32]);
    assert_eq!(plan.project_id.as_bytes(), b"project-e\xcc\x81");
    assert_ne!(plan.project_id, "project-\u{e9}");
    let mut altered = input();
    altered["project_id"] = json!("sibling");
    assert!(Plan::parse(&serde_json::to_vec(&altered).unwrap(), OsStr::new(&digest)).is_err());
}

#[test]
fn plan_refuses_ambiguous_or_invalid_authority() {
    for (key, replacement) in [
        ("owner_device", json!(["sibling"])),
        ("owner_generation", json!(0)),
        ("project_id", json!("")),
        ("incarnation", json!(Uuid::nil())),
        ("approved_evidence", json!("4A".repeat(32))),
        ("approved_evidence", json!("00".repeat(32))),
        ("owner_key_fingerprint", json!("00".repeat(32))),
        ("other_project", json!("sibling")),
    ] {
        let mut plan = input();
        plan[key] = replacement;
        assert!(parse(&serde_json::to_vec(&plan).unwrap()).is_err(), "{key}");
    }
    let input = input().to_string();
    let duplicate = format!("{{\"project_id\":\"sibling\",{}", &input[1..]);
    assert!(parse(duplicate.as_bytes()).is_err());
}

fn parse(bytes: &[u8]) -> Result<Plan, Box<dyn Error>> {
    Plan::parse(bytes, OsStr::new(&Digest::hash(bytes).to_string()))
}
