use super::*;
use serde_json::json;

fn reference_command_payload(
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Result<Digest, InvalidIdentity> {
    let bytes = serde_jcs::to_vec(&json!({"method": method, "project_id": project, "args": args}))
        .map_err(|_| InvalidIdentity)?;
    Ok(Digest::hash(&bytes))
}

#[test]
fn streaming_command_payload_matches_serde_jcs_byte_for_byte() {
    let cases = [
        ("task_edit", Some("proj-1"), json!({})),
        (
            "message_send",
            None,
            json!({
                "z": [true, false, null, -0.0, 0.1, 1e-7, 9007199254740991_i64, -9007199254740991_i64],
                "a": {"nested": "line1\nline2\"quote\"\\slash\u{0007}\u{20ac}\u{1f600}"}
            }),
        ),
        (
            "utf16_order",
            Some("proj-\"quoted\""),
            json!({
                "\u{E000}": "private-use-bmp",
                "\u{1F600}": "surrogate-pair-non-bmp",
                "\u{00E9}": "latin-e-acute",
                "ascii": 42
            }),
        ),
        (
            "large_nested",
            Some("proj-big"),
            json!({
                "items": (0..64).map(|i| json!({"id": i, "text": format!("payload-{i}"), "ratio": (i as f64) * 0.25})).collect::<Vec<_>>()
            }),
        ),
    ];
    for (method, project, args) in cases {
        let streamed = Digest::command_payload(method, project, &args).unwrap();
        let expected = reference_command_payload(method, project, &args).unwrap();
        assert_eq!(streamed, expected, "mismatch for {method}");
    }
}

#[test]
fn streaming_command_payload_rejects_unsafe_integers_identically_to_serde_jcs() {
    for bad in [
        json!({"n": 9_007_199_254_740_993_i64}),
        json!({"n": -9_007_199_254_740_993_i64}),
        json!({"nested": [{"n": u64::MAX}]}),
    ] {
        assert!(Digest::command_payload("task_edit", Some("p"), &bad).is_err());
        assert!(reference_command_payload("task_edit", Some("p"), &bad).is_err());
    }
    // Powers of two above 2^53 round-trip exactly in IEEE 754 binary64 and match serde_jcs.
    let exact = json!({"n": 9_007_199_254_740_992_i64});
    assert_eq!(
        Digest::command_payload("task_edit", Some("p"), &exact).unwrap(),
        reference_command_payload("task_edit", Some("p"), &exact).unwrap()
    );
}

#[test]
fn serde_json_map_iterates_ascii_keys_in_sorted_order() {
    // Guards proof_jcs::write_object's ASCII fast path against accidental
    // `serde_json/preserve_order` feature unification in the workspace.
    let mut map = serde_json::Map::new();
    for key in ["z", "a", "m", "B", "0", "_"] {
        map.insert(key.to_owned(), json!(1));
    }
    let keys: Vec<&str> = map.keys().map(String::as_str).collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(
        keys, sorted,
        "serde_json::Map must iterate in sorted order (preserve_order must stay disabled)"
    );
    let inserted = Value::Object(map);
    assert_eq!(
        Digest::command_payload("order_guard", Some("p"), &inserted).unwrap(),
        reference_command_payload("order_guard", Some("p"), &inserted).unwrap()
    );
}
