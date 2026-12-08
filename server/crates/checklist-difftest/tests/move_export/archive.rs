//! Owner archive selection entry of the 7Aa reader (parity row 195).

use super::fixture::Fixture;
use serde_json::{Value, json};
use std::fs;

fn manifest(fixture: &Fixture, output: &str) -> Value {
    serde_json::from_slice(&fs::read(fixture.root.join(output).join("manifest.json")).unwrap())
        .unwrap()
}

fn refuses(fixture: &Fixture, output: &str, selection: &Value, clue: &str) {
    let result = fixture.archive(output, selection);
    assert!(!result.status.success(), "accepted {selection}");
    let error = String::from_utf8(result.stderr).unwrap();
    assert!(error.contains(clue), "expected {clue:?} in {error:?}");
    assert!(!fixture.root.join(output).join("manifest.json").exists());
    fixture.verify_source_unchanged();
}

#[test]
fn archive_selection_seals_the_same_bundle_as_the_operator_fence() {
    let fixture = Fixture::new("archive-selection");
    let fenced = fixture.succeeds("fenced");
    let selection = fixture.selection();
    let result = fixture.archive("archived", &selection);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let archived = manifest(&fixture, "archived");
    fixture.verify_seal("archived", &archived);
    assert_eq!(archived["source_fence_id"], selection["selection_id"]);
    for key in [
        "source_incarnation",
        "source_fingerprint",
        "source_snapshot_id",
        "families",
        "files",
        "managed_inventory",
        "captured_at",
    ] {
        assert_eq!(archived[key], fenced[key], "{key}");
    }
    fixture.verify_source_unchanged();
}

#[test]
fn archive_selection_refuses_a_different_source() {
    let fixture = Fixture::new("archive-refusals");
    let base = fixture.selection();
    let cases = [
        (
            "source_incarnation",
            json!(uuid::Uuid::new_v4()),
            "captured store identity, manifest and source fence disagree",
        ),
        (
            "source_manifest_sha256",
            json!("0".repeat(64)),
            "capture manifest does not match the approved fence",
        ),
        (
            "captured_at",
            json!("2001-01-01T00:00:00Z"),
            "fence time differs from capture time",
        ),
        (
            "format",
            json!("checklist-source-fence"),
            "unsupported owner archive selection",
        ),
        (
            "selection_id",
            json!(uuid::Uuid::nil()),
            "unsupported owner archive selection",
        ),
    ];
    for (index, (key, value, clue)) in cases.into_iter().enumerate() {
        let mut selection = base.clone();
        selection[key] = value;
        refuses(&fixture, &format!("refused-{index}"), &selection, clue);
    }
}

#[test]
fn archive_selection_refuses_operator_fence_fields() {
    let fixture = Fixture::new("archive-fence-fields");
    let mut selection = fixture.selection();
    selection["fence_id"] = selection["selection_id"].clone();
    refuses(&fixture, "refused", &selection, "invalid JSON");
}
