use super::{
    line,
    wire::{exact, frame},
};
use crate::move_tool::projection::parse;

#[test]
fn stream_writer_keeps_case_and_punctuation_distinct_on_disk() {
    let work = SyntheticMove(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("checklist-stream-names-{}", uuid::Uuid::new_v4())),
    );
    std::fs::create_dir(&work.0).unwrap();
    let directory = super::Directory::open(&work.0).unwrap();
    let row = line(vec!["fixture".into()], "retained", serde_json::Value::Null);
    for table in [
        "records",
        "metadata",
        "commands",
        "events",
        "sqlite_sequence",
    ] {
        for label in [
            "name", "name:", "name::", "Name", "name~3a", "na/me", "é", "e\u{301}",
        ] {
            super::Stream::new(table, label)
                .write(&directory, &row)
                .unwrap();
        }
    }
    assert_eq!(std::fs::read_dir(&work.0).unwrap().count(), 40);
}

#[test]
fn jsonl_keeps_the_original_number_spelling() {
    let raw = r#"{"expires_at":1796155200.1234566,"metadata":[1.2345678901234568,1.2300E2,-0,18446744073709551616]}"#;
    let decoded = parse(raw).unwrap();
    let line = line(vec!["fixture".into()], "retained", decoded);
    let expected = format!(
        r#"{{"body":{raw},"disposition":"retained","key":["fixture"],"revision":null,"source_epic_payload":null,"source_ordinal":null}}"#
    );
    assert_eq!(frame(&line).unwrap(), expected.as_bytes());
}

#[test]
fn jsonl_keeps_source_tokens_and_utf16_key_order() {
    let raw = r#"{"\ue000":1e131072,"\ud800\udc00":2.4000}"#;
    let line = line(vec!["fixture".into()], "retained", parse(raw).unwrap());
    let prefix = "{\"body\":{\"\u{10000}\":2.4000,\"\u{e000}\":1e131072},";
    assert!(frame(&line).unwrap().starts_with(prefix.as_bytes()));
}

#[test]
fn recursive_projection_preserves_numeric_values_and_strips_text_by_type() {
    use crate::move_tool::projection::{self, Projection};

    let data = r#"{"checks":[{"result":"pass","bytes":1.25},{"bytes":"inline"},
        {"bytes":[1]},{"bytes":18446744073709551616}],"samples":[1.200E2,-0]}"#;
    let mut record = parse(data).unwrap();
    projection::record(&mut record, "review").unwrap();
    assert!(
        frame(&exact(&record))
            .unwrap()
            .windows(12)
            .any(|word| word == b"\"bytes\":1.25")
    );
    assert_eq!(record["checks"][1]["bytes"], "inline");

    for (schema, input, expected) in [
        (
            Projection::Command,
            r#"{"data":{"checks":[{"result":"pass","bytes":1.25},{"bytes":"inline"},{"bytes":[1]},
                   {"bytes":18446744073709551616},{"data":-0}],"reason":"keep"}}"#,
            r#"{"data":{"checks":[{"bytes":1.25,"result":"pass"},{},{},{"bytes":18446744073709551616},{"data":-0}],"reason":"keep"}}"#,
        ),
        (
            Projection::Backup,
            r#"{"data":{"format":"checklist-store-snapshot","status":"complete","details":[
                   {"data":1.2500},{"data":18446744073709551616},{"data":"hide"},{"data":[1]}]}}"#,
            r#"{"data":{"details":[{"data":1.2500},{"data":18446744073709551616},{},{}],"format":"checklist-store-snapshot","status":"complete"}}"#,
        ),
        (
            Projection::Metadata,
            r#"{"details":[{"bytes":"caption"},{"bytes":1.25},{"bytes":[1]}]}"#,
            r#"{"details":[{"bytes":"caption"},{"bytes":1.25},{"bytes":[1]}]}"#,
        ),
        (
            Projection::Record,
            r#"{"metadata":{"input":1.25,"wide":18446744073709551616,"text":"caption"},"item_id":"i",
                   "target_id":"t","review_basis_signature":"b","candidate_ids":[]}"#,
            r#"{"candidate_ids":[],"item_id":"i","metadata":{"input":1.25,"text":"caption","wide":18446744073709551616},"review_basis_signature":"b","target_id":"t"}"#,
        ),
    ] {
        let mut value = parse(input).unwrap();
        projection::project(&mut value, schema);
        assert_eq!(frame(&exact(&value)).unwrap(), expected.as_bytes());
    }

    let mut event =
        parse(r#"{"reason":{"bytes":1.25,"data":[18446744073709551616,"caption"]}}"#).unwrap();
    assert!(!projection::event("task_archive", &mut event).unwrap());
    assert_eq!(
        frame(&exact(&event)).unwrap(),
        br#"{"reason":{"bytes":1.25,"data":[18446744073709551616,"caption"]}}"#
    );
}

struct SyntheticMove(std::path::PathBuf);

impl Drop for SyntheticMove {
    fn drop(&mut self) {
        if self.0.is_dir() {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

#[test]
fn accepted_move_fixtures_export_and_complete_the_independent_ledger() {
    for case in ["exportable-tags", "exportable-move-bounds"] {
        verify_synthetic_export(case);
    }
}

fn verify_synthetic_export(case: &str) {
    use crate::move_tool::{capture::Capture, export, sha256};
    use std::{fs, path::Path, process::Command};

    let difftest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../checklist-difftest");
    let work = SyntheticMove(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("checklist-export-{}", uuid::Uuid::new_v4())),
    );
    let source = Command::new("python3")
        .arg("-B")
        .arg(difftest.join("fixtures/7Ab/make_projection.py"))
        .arg(&work.0)
        .arg(case)
        .output()
        .unwrap();
    assert!(
        source.status.success(),
        "{case}: {}",
        String::from_utf8_lossy(&source.stderr)
    );
    let capture = work.0.join("capture");
    let fence = work.0.join("fence.json");
    let bundle = work.0.join("exported");
    let digest = sha256(&fs::read(&fence).unwrap());
    let source = Capture::open(&capture, &fence, &digest).unwrap();
    export(source, bundle.clone(), "local-wire-test").unwrap();
    let verifier = r#"
import sys
from hashlib import sha256
from pathlib import Path
from verify import verify
work, capture, fence, bundle, fence_sha = sys.argv[1:]
manifest = sha256((Path(bundle) / 'manifest.json').read_bytes()).hexdigest()
result = verify({'scratch': work, 'capture': capture, 'fence': fence, 'bundle': bundle,
                 'fence_sha256': fence_sha, 'manifest_sha256': manifest}, source_only=True, preflight=True)
assert result['status'] == 'source_verified'
"#;
    let result = Command::new("python3")
        .args(["-B", "-c", verifier])
        .env("PYTHONPATH", difftest.join("src/move_verify"))
        .arg(&work.0)
        .arg(capture)
        .arg(fence)
        .arg(bundle)
        .arg(digest)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{case}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
