//! Owner archive selection entry of the 7Aa reader (parity row 195).

use super::fixture::Fixture;
use serde_json::{Value, json};
use std::{fs, process::Output};

fn manifest(fixture: &Fixture, output: &str) -> Value {
    serde_json::from_slice(&fs::read(fixture.root.join(output).join("manifest.json")).unwrap())
        .unwrap()
}

fn refuses(fixture: &Fixture, output: &str, selection: &Value, clue: &str) {
    refused(fixture, output, fixture.archive(output, selection), clue);
}

fn refused(fixture: &Fixture, output: &str, result: Output, clue: &str) {
    assert!(!result.status.success(), "accepted {output}");
    let error = String::from_utf8(result.stderr).unwrap();
    assert!(error.contains(clue), "expected {clue:?} in {error:?}");
    assert!(!fixture.root.join(output).join("manifest.json").exists());
    fixture.verify_source_unchanged();
}

#[test]
fn archive_selection_seals_a_marked_bundle_of_the_same_source() {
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
    // The archive marker is in the fingerprint preimage, so the fingerprint and
    // the snapshot seal differ from the fenced bundle; the content is the same.
    for key in ["source_fingerprint", "source_snapshot_id"] {
        assert_ne!(archived[key], fenced[key], "{key}");
    }
    for key in [
        "source_incarnation",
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
            "captured store identity, manifest and owner archive selection disagree",
        ),
        (
            "source_manifest_sha256",
            json!("0".repeat(64)),
            "capture manifest does not match the owner archive selection",
        ),
        (
            "captured_at",
            json!("2001-01-01T00:00:00Z"),
            "selection time differs from capture time",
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
        (
            "source_incarnation",
            json!(uuid::Uuid::nil()),
            "unsupported owner archive selection",
        ),
        (
            "source_manifest_sha256",
            json!("z".repeat(64)),
            "unsupported owner archive selection",
        ),
        ("version", json!(2), "unsupported owner archive selection"),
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
    refuses(
        &fixture,
        "refused",
        &selection,
        "unsupported owner archive selection",
    );
}

#[test]
fn archive_selection_refuses_an_unsafe_document() {
    let fixture = Fixture::new("archive-unsafe-documents");
    let selection = serde_json::to_vec(&fixture.selection()).unwrap();
    let inside = fixture.root.join("capture/selection.json");
    fs::write(&inside, &selection).unwrap();
    let result = fixture.archive_at("inside", &inside);
    fs::remove_file(&inside).unwrap();
    refused(
        &fixture,
        "inside",
        result,
        "path must be outside the capture",
    );

    let target = fixture.root.join("linked-target.json");
    fs::write(&target, &selection).unwrap();
    let link = fixture.root.join("linked-selection.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let result = fixture.archive_at("linked", &link);
    refused(&fixture, "linked", result, "filesystem loop");

    let mut large = selection;
    large.extend(std::iter::repeat_n(b' ', 4_097));
    let path = fixture.root.join("large-selection.json");
    fs::write(&path, large).unwrap();
    let result = fixture.archive_at("large", &path);
    refused(
        &fixture,
        "large",
        result,
        "capture document exceeds its byte bound",
    );
}
