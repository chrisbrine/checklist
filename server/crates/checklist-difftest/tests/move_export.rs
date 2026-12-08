mod move_export {
    mod archive;
    mod descriptor_regression;
    pub(super) mod fixture;
    mod regressions;
}

use move_export::fixture::{FAMILIES, Fixture, sha};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs};

#[test]
fn singleton_and_namespace_metadata_get_distinct_sealed_streams() {
    let fixture = Fixture::new("distinct-stream-names");
    let manifest = fixture.succeeds("output");
    for (label, suffix, key, value) in [
        (
            "command-operation-purge-epoch",
            "",
            "command-operation-purge-epoch",
            "singleton",
        ),
        (
            "command-operation-purge-epoch:",
            "~3a",
            "command-operation-purge-epoch:fixture",
            "scoped",
        ),
    ] {
        let name = format!("metadata--command-operation-purge-epoch{suffix}");
        let family = manifest["families"]
            .as_array()
            .unwrap()
            .iter()
            .find(|family| family["table"] == "metadata" && family["label"] == label)
            .unwrap();
        assert_eq!(family["path"], format!("records/{name}.ndjson"));
        let rows = fixture.rows("output", &name);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["key"], json!([key]));
        assert_eq!(rows[0]["body"]["value"], value);
    }
    fixture.verify_seal("output", &manifest);
    fixture.verify_source_unchanged();
}

#[test]
fn every_swift_family_has_an_ordered_verified_stream_and_the_deleted_event_tail_survives() {
    let fixture = Fixture::new("valid");
    let first = fixture.succeeds("first");
    let second = fixture.succeeds("second");
    assert_eq!(first, second);
    assert_eq!(first["format"], "checklist-move");
    assert_eq!(first["version"], 2);
    assert_eq!(first["schema_version"], 6);
    assert_eq!(first["event_head"], "10");
    assert_eq!(first["sqlite_event_high_water"], "9007199254740993");
    check_manifest_fields(&first);
    check_family_streams(&fixture, &first);
    let families = first["families"].as_array().unwrap();
    let project = fixture.rows("first", "records--project");
    assert_eq!(project[0]["source_ordinal"], "-42");
    let messages = fixture.rows("first", "records--message");
    let ids: Vec<_> = messages
        .iter()
        .map(|r| r["key"][0].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["fixture-message", "m-a", "m-é", "m-é", "m-🧾"]);
    assert_eq!(messages[1]["source_ordinal"], "904");
    let tag = fixture.rows("first", "records--tag");
    assert_eq!(tag[1]["source_epic_payload"], "payload_too_large");
    assert_eq!(tag[2]["revision"], "9007199254740993");
    assert_eq!(
        tag[2]["body"]["data"]["revision"],
        9_007_199_254_740_993_u64
    );
    check_event_tail(&fixture);
    assert_eq!(
        families.iter().find(|f| f["table"] == "cursors").unwrap()["counts"]["excluded"],
        1
    );
    fixture.verify_seal("first", &first);
    fixture.verify_source_unchanged();
}

fn check_manifest_fields(first: &Value) {
    let fields: BTreeSet<_> = first
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        BTreeSet::from([
            "format",
            "version",
            "source_fingerprint",
            "schema_version",
            "captured_at",
            "source_snapshot_id",
            "source_fence_id",
            "event_head",
            "sqlite_event_high_water",
            "files",
            "families",
            "managed_inventory",
            "exporter_build",
            "source_incarnation",
        ])
    );
}

fn check_family_streams(fixture: &Fixture, first: &Value) {
    let registry: BTreeSet<_> = FAMILIES.split_whitespace().collect();
    assert_eq!(registry.len(), 64);
    let families = first["families"].as_array().unwrap();
    let actual: BTreeSet<_> = families
        .iter()
        .filter(|family| family["table"] == "records")
        .map(|family| family["label"].as_str().unwrap())
        .collect();
    assert_eq!(actual, registry);
    for label in registry {
        let rows = fixture.rows("first", &format!("records--{label}"));
        assert!(!rows.is_empty(), "{label}");
        let family = families
            .iter()
            .find(|family| family["table"] == "records" && family["label"] == label)
            .unwrap();
        let count: u64 = family["counts"]
            .as_object()
            .unwrap()
            .values()
            .map(|count| count.as_u64().unwrap())
            .sum();
        assert_eq!(count, rows.len() as u64);
        let bytes = fs::read(
            fixture
                .root
                .join("first")
                .join(family["path"].as_str().unwrap()),
        )
        .unwrap();
        assert_eq!(family["sha256"], sha(&bytes));
        assert!(bytes.ends_with(b"\n"));
    }
}

fn check_event_tail(fixture: &Fixture) {
    let event_rows = fixture.rows("first", "events--events");
    assert_eq!(event_rows[0]["key"][0], 2);
    assert_eq!(event_rows[1]["key"][0], 10);
    assert_eq!(
        event_rows[1]["body"]["data"]["revision"],
        9_007_199_254_740_993_u64
    );
    let first_event =
        fs::read_to_string(fixture.root.join("first/records/events--events.ndjson")).unwrap();
    assert!(first_event.starts_with("{\"body\":{"));
    let allocation = fixture.rows("first", "sqlite_sequence--events");
    assert_eq!(allocation[0]["body"]["seq"], "9007199254740993");
}

#[test]
fn descriptors_and_source_lineage_survive_all_swift_manifest_formats() {
    for case in ["valid", "compact-2", "compact-3"] {
        let fixture = Fixture::new(case);
        let report = fixture.succeeds("output");
        let inventory = fixture.inventory("output", &report["managed_inventory"]);
        assert_eq!(inventory.len(), 4);
        let attachment = inventory
            .iter()
            .find(|i| i["source"]["family"] == "attachment")
            .unwrap();
        assert_eq!(
            attachment["source"],
            json!({
                "family":"attachment", "source_ref":"fixture-attachment", "representation":"original",
                "project_id":"fixture-project", "ticket_id":"fixture-task",
            })
        );
        assert_eq!(
            fs::read(
                fixture
                    .root
                    .join("output")
                    .join(attachment["locator"].as_str().unwrap())
            )
            .unwrap(),
            b"fixture content"
        );
        let link = inventory.iter().find(|i| i["kind"] == "symlink").unwrap();
        let link_file = fixture
            .root
            .join("output")
            .join(link["locator"].as_str().unwrap());
        assert!(!fs::symlink_metadata(&link_file).unwrap().is_symlink());
        assert_eq!(fs::read(link_file).unwrap(), b"a.txt");
        assert_eq!(inventory[3]["reason"], "output_not_recorded");
        assert_eq!(inventory[3]["locator"], Value::Null);
        assert_eq!(
            fixture
                .inventory("output", &report["files"])
                .iter()
                .filter(|f| f["path"].as_str().unwrap().starts_with("managed/"))
                .count(),
            2
        );
        fixture.verify_seal("output", &report);
        fixture.verify_source_unchanged();
    }
}

#[test]
fn redacts_nested_authority_and_keeps_exact_backup_proof_and_graph_audit() {
    for case in ["valid", "foreign-backup"] {
        let fixture = Fixture::new(case);
        let report = fixture.succeeds("output");
        fixture.assert_no_capabilities(&report);
        let retired = fixture.rows("output", "commands--tombstoned");
        assert_eq!(
            retired[0]["body"]["result"],
            json!({"pruned":true,"retention_days":30})
        );
        let read = fixture.rows("output", "commands--redacted");
        let read = read
            .iter()
            .find(|row| row["key"][1] == "00000000-0000-4000-8000-000000000013")
            .unwrap();
        assert_eq!(read["body"]["result"]["data"]["id"], "fixture-attachment");
        let kept_marker = fixture.rows("output", "commands--retained");
        assert!(
            kept_marker
                .iter()
                .any(|row| row["body"]["result"]["_media_deletion_receipt"] == "fixture-receipt")
        );
        assert_eq!(read["body"]["result"]["data"].as_object().unwrap().len(), 1);
        let kept = fixture.rows("output", "metadata--media-round-deletion-kept~3a");
        assert_eq!(
            kept[0]["body"]["value"][0]["attachment_id"],
            "fixture-attachment"
        );
        check_backup_proof(&fixture, case, &report);
        check_graph_audit(&fixture);
    }
}

fn check_backup_proof(fixture: &Fixture, case: &str, report: &Value) {
    let backup = fixture.rows("output", "metadata--command-operation~3a");
    let body = &backup[0]["body"];
    assert_eq!(body["value"]["state"], "failed");
    assert_eq!(body["value"]["error"]["code"], "OPERATION_INTERRUPTED");
    assert!(body["value"]["error_result_command_id"].is_string());
    if case == "valid" {
        let proof = &body["backup_commit_proof"];
        assert_eq!(proof["source_incarnation"], report["source_incarnation"]);
        assert_eq!(proof["receipt"]["data"]["status"], "complete");
        assert!(proof["receipt"]["data"].get("path").is_none());
    } else {
        assert!(body.get("backup_commit_proof").is_none());
    }
}

fn check_graph_audit(fixture: &Fixture) {
    let jobs = fixture.rows("output", "records--storage_job");
    let page = jobs
        .iter()
        .find(|row| row["body"]["data"]["cause"] == "descriptor_page")
        .unwrap();
    assert_eq!(
        page["body"]["data"]["media_initial_files"][0]["status"],
        "held"
    );
    let receipt = jobs
        .iter()
        .find(|row| row["body"]["data"]["cause"] == "media_round_delete")
        .unwrap();
    assert_eq!(receipt["source_ordinal"], "952");
    let watermark = fixture.rows("output", "metadata--ticket-cleanup-backup-seen~3a");
    assert_eq!(watermark[0]["body"]["value"], "9223372036854775807");
    let consumed = fixture.rows("output", "metadata--ticket-cleanup-copy-retry-seen~3a");
    assert_eq!(consumed[0]["body"]["value"], true);
}

#[test]
fn refuses_unfinished_or_unexplained_graph_state_and_malformed_rows() {
    for (case, clue) in [
        ("graph", "unfinished media-round deletion"),
        ("history", "unfinished media-round deletion"),
        ("membership", "unfinished media-round deletion"),
        ("handoff", "unfinished media-round deletion"),
        ("successor", "unfinished media-round deletion"),
        ("deleting-receipt", "still deleting"),
        ("orphan-page", "parentless descriptor page"),
        ("foreign-page", "outside the settled scoped parent"),
        ("missing-page", "missing active descriptor"),
        ("missing-kept", "missing active descriptor or kept"),
        ("wrong-command-digest", "command digest disagrees"),
        ("unknown-key", "unrecognized namespace"),
        ("unknown-record", "unknown record family"),
        ("bad-high-water", "expected SQLite INTEGER"),
        ("bad-json", "duplicate JSON object key"),
    ] {
        Fixture::new(case).refuses("output", clue);
    }
}

#[test]
fn refuses_unpinned_inputs_and_publishes_no_manifest_on_failure() {
    for (case, clue) in [
        ("traversal", "unsafe path component"),
        ("absolute", "unsafe path component"),
        ("ancestor-symlink", "descriptor I/O failed"),
        ("file-symlink", "descriptor I/O failed"),
        ("database-symlink", "descriptor I/O failed"),
        ("fifo", "must be a regular file"),
        ("missing-file", "descriptor I/O failed"),
        ("wrong-bytes", "managed content digest differs"),
        (
            "omitted-descriptor",
            "required managed representation lacks",
        ),
        ("link-escape", "captured link escapes"),
        ("wal", "SQLite journal or sidecar"),
        ("wal-header", "normalized rollback-mode SQLite header"),
        ("foreign-fence", "source fence disagree"),
        ("db-digest", "source byte count exceeds the manifest"),
    ] {
        Fixture::new(case).refuses("output", clue);
    }
    let fixture = Fixture::new("valid");
    fixture.refuse_with_digest("output", &"0".repeat(64), "approved digest");
    fixture.refuses("capture/nested-output", "path must be outside");
    assert!(!fixture.root.join("capture/nested-output").exists());
    fixture.verify_source_unchanged();
}

#[test]
fn proves_pruned_backup_success_and_exports_inert_anchors_for_unexecuted_commands() {
    for case in [
        "backup-pruned",
        "foreign-pruned",
        "operation-anchor",
        "operation-anchor-no-slot",
    ] {
        let fixture = Fixture::new(case);
        fixture.succeeds("output");
        let operations = fixture.rows("output", "metadata--command-operation~3a");
        let body = &operations[0]["body"];
        if case == "backup-pruned" {
            let proof = &body["backup_commit_proof"];
            assert_eq!(proof["semantic_commit"], true);
            assert_eq!(proof["command_disposition"], "tombstoned");
            assert_eq!(proof["receipt"], json!({"pruned":true,"retention_days":30}));
            assert_eq!(proof["event_id"], "fixture-backup-event");
        } else {
            assert!(body.get("backup_commit_proof").is_none());
        }
        if case.starts_with("operation-anchor") {
            let anchor = &body["command_anchor"];
            assert_eq!(anchor["semantic_commit"], false);
            assert_eq!(anchor["command_id"], body["value"]["command_id"]);
            assert_eq!(anchor["intent_digest"], body["value"]["digest"]);
            assert_eq!(
                body["value"]["error_result_command_id"].is_string(),
                case == "operation-anchor"
            );
            let manifest: Value = serde_json::from_slice(
                &fs::read(fixture.root.join("output/manifest.json")).unwrap(),
            )
            .unwrap();
            for family in manifest["families"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|f| f["table"] == "commands")
            {
                let label = family["label"].as_str().unwrap();
                let rows = fixture.rows("output", &format!("commands--{label}"));
                assert!(
                    rows.iter()
                        .all(|line| line["key"][1] != anchor["command_id"])
                );
            }
        }
    }
}

#[test]
fn keeps_audit_pages_when_the_settled_round_has_no_file_descriptors() {
    let fixture = Fixture::new("kept-only");
    fixture.succeeds("output");
    let kept = fixture.rows("output", "metadata--media-round-deletion-kept~3a");
    assert_eq!(kept[0]["body"]["value"][0]["task_id"], "fixture-task");
    let receipt = fixture
        .rows("output", "records--storage_job")
        .into_iter()
        .find(|row| row["body"]["data"]["cause"] == "media_round_delete")
        .unwrap();
    assert_eq!(
        receipt["body"]["data"]["deletion"]["kept_attachment_count"],
        1
    );
    assert!(
        receipt["body"]["data"]
            .get("descriptor_page_generation")
            .is_none()
    );
}

#[test]
fn preserves_inline_first_reply_and_retired_media_command_lineage() {
    let inline = Fixture::new("inline-paged");
    inline.succeeds("output");
    let results = inline.rows("output", "commands--retained");
    let row = results
        .iter()
        .find(|row| row["body"]["result"]["byte_deletion_receipt_id"] == "fixture-receipt")
        .unwrap();
    let expected_file = serde_json::json!({"relative_path": "objects/old.bin",
        "representation": "original", "status": "held",
        "reason": "pending_cleanup", "reasons": ["pending_cleanup"]});
    assert_eq!(row["body"]["result"]["cleanup_state"], "pending");
    assert_eq!(row["body"]["result"]["files"][0], expected_file);

    let retired = Fixture::new("media-retired");
    retired.succeeds("output");
    let results = retired.rows("output", "commands--tombstoned");
    assert!(
        results
            .iter()
            .any(|row| row["key"][1] == "00000000-0000-4000-8000-000000000011")
    );
    let events = retired.rows("output", "events--events");
    assert_eq!(
        events.last().unwrap()["body"]["data"]["round_id"],
        "deleted-fixture-round"
    );
    let jobs = retired.rows("output", "records--storage_job");
    let receipt = &jobs
        .iter()
        .find(|row| row["key"][0] == "fixture-receipt")
        .unwrap()["body"]["data"];
    assert_eq!(receipt["state"], "completed");
    assert_eq!(receipt["media_graph_cleanup_state"], "pending");
    let page = &jobs
        .iter()
        .find(|row| row["body"]["data"]["cause"] == "descriptor_page")
        .unwrap()["body"]["data"];
    assert_eq!(page["objects"][0]["state"], "removed");
    assert_eq!(page["media_initial_files"][0], expected_file);
}

#[test]
fn unknown_event_kind_keeps_identity_and_gets_only_a_redacted_status() {
    let fixture = Fixture::new("unknown-event");
    let manifest = fixture.succeeds("output");
    let events = fixture.rows("output", "events--events");
    let row = &events[1];
    assert_eq!(row["key"], json!([7, "fixture-unknown-event"]));
    assert_eq!(row["disposition"], "redacted");
    assert_eq!(row["source_epic_payload"], "valid");
    assert_eq!(row["body"]["data"]["reason"], "unrecognized_event_variant");
    fixture.assert_no_capabilities(&manifest);
}
