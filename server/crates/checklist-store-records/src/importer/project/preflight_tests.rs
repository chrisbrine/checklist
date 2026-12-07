use super::*;
use crate::importer::{files::Root, project::sql_json};
use checklist_move_json::{decode_value, frame, limits};
use serde_json::{Value, json};
use sqlx::{Encode, Postgres, postgres::PgArgumentBuffer};
use std::collections::BTreeMap;

fn bundle() -> Bundle {
    Bundle {
        root: Root::open(Path::new(".")).unwrap(),
        manifest: [0; 32],
        snapshot: [0; 32],
        fingerprint: [0; 32],
        fence: Uuid::nil(),
        incarnation: Uuid::nil(),
        captured_at: time::OffsetDateTime::UNIX_EPOCH,
        event_head: 0,
        high_water: 0,
        families: Vec::new(),
        files: BTreeMap::new(),
        managed: crate::importer::bundle::ManagedInventory::Inline(Vec::new()),
        managed_charge: Default::default(),
        manifest_bytes: 0,
    }
}

#[tokio::test]
async fn dry_import_reaches_the_session_provider_binding() {
    let bundle = bundle();
    let source = Source::new(&bundle).unwrap();
    let mut check = Check {
        source: &source,
        report: PreflightReport::default(),
        ordinals: HashSet::new(),
        marks: receipts::Marks::default(),
    };
    let family: Family = serde_json::from_value(json!({
        "table":"records", "label":"session", "counts":{"retained":1},
        "sha256":"", "path":null,
    }))
    .unwrap();
    let row = |provider: String| Line {
        body: json!({"project_id":"project", "data":{
            "project_id":"project", "id":"session", "revision":1,
            "provider":provider, "project_ids":["project"],
        }}),
        key: vec!["session".into()],
        revision: 1.into(),
        disposition: "retained".into(),
        source_epic_payload: "valid".into(),
        source_ordinal: Value::Null,
    };
    let refusal = Error::Unproved("source identity cannot be represented in PostgreSQL");
    for (bytes, expected) in [(512, Ok(())), (513, Err(refusal))] {
        let mut wire = frame(&row("p".repeat(bytes))).unwrap();
        wire.push(b'\n');
        assert_eq!(check.row(&family, &wire).await, expected);
    }
}

#[test]
fn sql_binding_preserves_the_cleanup_head_decimal() {
    let input = r#"{"limits":[{"maximum":1.25}]}"#;
    let planning = decode_value(input).unwrap();
    let mut encoded = PgArgumentBuffer::default();
    let _ = Encode::<Postgres>::encode(sql_json(&planning), &mut encoded).unwrap();
    assert_eq!(encoded[0], 1, "jsonb binary wire version");
    assert_eq!(&encoded[1..], input.as_bytes());
    let readback = decode_value(std::str::from_utf8(&encoded[1..]).unwrap()).unwrap();
    assert!(readback["limits"][0]["maximum"].is_number());
    assert_eq!(readback, planning);
}

#[test]
fn refusal_count_keeps_at_most_the_first_thousand_entries() {
    let mut report = PreflightReport::default();
    let maximum = limits::get("source_refusal_entries") as u64;
    for row in 1..=maximum + 2 {
        report.record(
            "records/records--session.ndjson",
            row,
            Err(Error::Invalid("provider is too long")),
        );
    }
    report.record(
        "metadata/command-operation.ndjson",
        1,
        Err(Error::Conflict("saved command identity")),
    );
    let report = serde_json::to_value(report).unwrap();
    assert_eq!(report["total"], maximum + 3);
    assert_eq!(
        report["by_reason"]["invalid move input (provider is too long)"],
        maximum + 2
    );
    assert_eq!(
        report["by_reason"]["move conflict (saved command identity)"],
        1
    );
    let entries = report["entries"].as_array().unwrap();
    assert_eq!(entries.len() as u64, maximum);
    assert_eq!(entries.last().unwrap()["ordinal"], maximum);
}

#[tokio::test]
async fn real_sealed_fixtures_exercise_derived_projection_routes_offline() {
    for case in [
        "committed-backup",
        "storage-history",
        "object-references",
        "settled-deletion-inline",
    ] {
        let fixture = SyntheticBundle::build(case);
        let manifest = std::fs::read(fixture.0.join("bundle/manifest.json")).unwrap();
        let bundle = Bundle::open(
            &fixture.0.join("bundle"),
            crate::importer::digest(&manifest),
        )
        .unwrap();
        let result = serde_json::to_value(check_bundle(&bundle).await.unwrap()).unwrap();
        assert_eq!(result["total"], 0, "{case}: {result}");
    }
}

#[tokio::test]
async fn retired_attachment_read_passes_shared_import_projection() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../checklist-difftest/fixtures/7Ac/retired-attachment-read")
        .canonicalize()
        .unwrap();
    let mut bundle = bundle();
    bundle.root = Root::open(&fixture).unwrap();
    bundle.incarnation = "00000000-0000-4000-8000-000000000024".parse().unwrap();
    bundle.families = [
        ("commands", "tombstoned", "tombstoned"),
        ("metadata", "command-operation:", "retained"),
    ]
    .into_iter()
    .map(|(table, label, disposition)| {
        serde_json::from_value(json!({
            "table":table, "label":label, "counts":{(disposition):1}, "sha256":"",
            "path":format!("records/{table}--{}.ndjson", label.trim_end_matches(':')),
        }))
        .unwrap()
    })
    .collect();
    let result = serde_json::to_value(check_bundle(&bundle).await.unwrap()).unwrap();
    assert_eq!(result["total"], 0, "{result}");

    bundle.incarnation = Uuid::nil();
    let result = serde_json::to_value(check_bundle(&bundle).await.unwrap()).unwrap();
    assert_eq!(result["total"], 1, "{result}");
    assert_eq!(
        result["entries"][0]["reason"],
        Error::Unproved("operation's original terminal success").to_string(),
    );
}

struct SyntheticBundle(std::path::PathBuf);

impl SyntheticBundle {
    fn build(case: &str) -> Self {
        let root = Self(
            std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("checklist-preflight-{}", Uuid::new_v4())),
        );
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../checklist-difftest/fixtures/7Ab/make_projection.py");
        let output = std::process::Command::new("python3")
            .arg("-B")
            .arg(fixture)
            .arg(&root.0)
            .arg(case)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        root
    }
}

impl Drop for SyntheticBundle {
    fn drop(&mut self) {
        if self.0.is_dir() {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
