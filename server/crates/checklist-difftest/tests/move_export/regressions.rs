use super::fixture::Fixture;
use serde_json::json;
use std::fs;

#[test]
fn the_storage_ordinal_scan_requires_the_swift_primary_index_layout() {
    Fixture::new("unsupported-record-index").refuses("output", "unsupported records primary index");
}

#[test]
fn refuses_to_publish_a_cursor_inside_immutable_media_basis_bytes() {
    Fixture::new("encoded-media-cursor")
        .refuses("output", "Swift media basis contains a legacy cursor");
}

#[test]
fn retains_an_immutable_media_basis_with_safe_material_text() {
    let fixture = Fixture::new("encoded-media-proof");
    fixture.succeeds("output");
    let targets = fixture.rows("output", "records--media_item_target");
    let target = targets
        .iter()
        .find(|row| row["key"][0] == "fixture-encoded-target")
        .unwrap();
    let data = &target["body"]["data"];
    assert_eq!(data["metadata"]["qa_grade"], "data: retained material text");
    assert!(
        data["content_basis_base64"]
            .as_str()
            .unwrap()
            .starts_with("Mjg6Y2hlY2tsaXN0Lm1lZGlh")
    );
    assert_eq!(data["content_signature"].as_str().unwrap().len(), 64);
    assert!(
        data["material_definition_base64"]
            .as_str()
            .unwrap()
            .starts_with("Mzg6Y2hlY2tsaXN0Lm1lZGlh")
    );
    assert_eq!(
        data["material_definition_signature"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
}

#[test]
fn swift_cursors_do_not_survive_in_any_stream() {
    let fixture = Fixture::new("typed-projection");
    let manifest = fixture.succeeds("output");
    for file in fixture.inventory("output", &manifest["files"]) {
        let path = file["path"].as_str().unwrap();
        let bytes = fs::read(fixture.root.join("output").join(path)).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for marker in [
            "SYNTHETIC_CURSOR_FIXTURE",
            "SYNTHETICMEDIACURSOR",
            "SYNTHETICCONTEXTTOKEN",
            "SYNTHETICTYPETOKEN",
            "SYNTHETICVERSIONTOKEN",
        ] {
            assert!(
                !text.contains(marker),
                "legacy cursor or read capability escaped into {path}: {marker}"
            );
        }
    }
    fixture.assert_no_capabilities(&manifest);
}

#[test]
fn media_schema_metadata_and_ticket_text_keep_their_business_values() {
    let fixture = Fixture::new("typed-projection");
    fixture.succeeds("output");
    let metadata = json!({"qa_grade":"data: QA prose", "cost":3.25, "approved":true,
                          "label_token":"normal", "review_basis_base64":"ordinary business text"});
    let targets = fixture.rows("output", "records--media_item_target");
    let target = targets
        .iter()
        .find(|row| row["key"][0] == "fixture-metadata-target")
        .unwrap();
    assert_eq!(target["body"]["data"]["metadata"], metadata);
    let commands = fixture.rows("output", "commands--redacted");
    let receipt = commands
        .iter()
        .find(|row| row["key"][1] == "00000000-0000-4000-8000-000000000019")
        .unwrap();
    assert_eq!(
        receipt["body"]["result"]["data"]["target"]["metadata"],
        metadata
    );
    let messages = fixture.rows("output", "records--message");
    let note = messages
        .iter()
        .find(|row| row["key"][0] == "fixture-prose")
        .unwrap();
    assert_eq!(
        note["body"]["data"]["body"],
        "data: this is a plain ticket note"
    );
}

#[test]
fn media_intake_scalar_maps_survive_in_rows_frozen_plans_and_saved_replies() {
    let fixture = Fixture::new("media-intake-copies");
    fixture.succeeds("output");
    let check_row = |row: &serde_json::Value| {
        assert_eq!(row["id"], "fixture-intake-row");
        assert_eq!(
            row["metadata"],
            json!({"qa_grade": "approved", "review_basis_base64": "ordinary business text",
                   "checked": true, "score": 3.25})
        );
        assert_eq!(
            row["columns"],
            json!({"source_grade": "approved", "proof_label": "ordinary business text",
                   "review_basis_base64": "literal source text", "checked": true,
                   "score": 3.25, "empty": null})
        );
    };
    let rows = fixture.rows("output", "records--media_intake_row");
    check_row(
        &rows
            .iter()
            .find(|row| row["key"][0] == "fixture-intake-row")
            .unwrap()["body"]["data"],
    );
    let plans = fixture.rows("output", "records--media_intake_plan");
    let plan = &plans
        .iter()
        .find(|row| row["key"][0] == "fixture-intake-plan")
        .unwrap()["body"]["data"];
    check_row(&plan["rows"][0]);

    let commands = fixture.rows("output", "commands--redacted");
    for (id, wrapped) in [
        ("00000000-0000-4000-8000-000000000019", false),
        ("00000000-0000-4000-8000-00000000001b", true),
    ] {
        let saved = &commands.iter().find(|row| row["key"][1] == id).unwrap()["body"]["result"];
        let intake = if wrapped { &saved["data"] } else { saved };
        check_row(&intake["rows"][0]);
        check_row(&intake["plan"]["rows"][0]);
        assert!(intake["rows"][0].get("path").is_none());
        assert!(intake["plan"]["rows"][0].get("path").is_none());
        assert_eq!(intake["plan"]["digest"], plan["digest"]);
    }
}

#[test]
fn exact_swift_event_actions_keep_their_declared_fields() {
    let fixture = Fixture::new("swift-event-variants");
    fixture.succeeds("output");
    let events = fixture.rows("output", "events--events");
    let event = |id: &str| events.iter().find(|row| row["key"][1] == id).unwrap();
    let data = |id: &str| &event(id)["body"]["data"];
    for kind in ["human_approval_pass", "human_approval_reject"] {
        assert_eq!(
            data(kind),
            &json!({"review_id":"r","manifest_id":"m","attachment_id":"a"})
        );
    }
    for kind in ["finding_resolved", "finding_rejected"] {
        assert_eq!(
            data(kind),
            &json!({"finding_id":"f","resolution_id":"s","review_id":"r"})
        );
    }
    for kind in ["message_acknowledged", "message_addressed"] {
        assert_eq!(data(kind), &json!({"reaction":"thumbs_up"}));
    }
    check_workflow_events(data);
    check_review_events(data);
    check_unrecognized_and_bulk_events(event, data);
}

fn check_workflow_events<'a>(data: impl Fn(&str) -> &'a serde_json::Value) {
    for action in ["start", "checkpoint", "finish", "takeover", "resume"] {
        let kind = format!("triage_orchestration_{action}");
        assert_eq!(
            data(&kind),
            &json!({
                "orchestration":{"id":"o","progress":"data: checkpoint text",
                                 "missed_note_windows":[{"native_closure_ref":"n","cutover_ref":"c"}]},
                "member_claims_unchanged":true,"memberships_unchanged":true,"plan":action == "finish"
            })
        );
    }
    for action in ["add", "remove", "move"] {
        assert_eq!(
            data(&format!("epic_member_{action}")),
            &json!({"task_id":"fixture-task","from_epic_id":"origin"})
        );
    }
    for action in ["archive", "unarchive", "trash", "restore"] {
        assert_eq!(
            data(&format!("task_{action}")),
            &json!({"origin":"agent","reason":"synthetic reason"})
        );
    }
}

fn check_review_events<'a>(data: impl Fn(&str) -> &'a serde_json::Value) {
    for verdict in ["pass", "reject", "blocked", "evidence_missing", "not_run"] {
        let body = data(&format!("review_{verdict}"));
        assert_eq!(body["review_id"], "r");
        assert_eq!(body["review_request_id"], "q");
        assert_eq!(body["manifest_id"], "m");
        assert_eq!(body["reviewer"], "fixture-owner");
        assert_eq!(body["submitted_draft"], false);
        match verdict {
            "blocked" => assert_eq!(body["blocked_on"], "reviewer"),
            "evidence_missing" => assert_eq!(body["reason"], "missing artifact"),
            "not_run" => {
                assert_eq!(body["reason"], "no input");
                assert_eq!(body["check"], "build");
            }
            _ => {}
        }
    }
}

fn check_unrecognized_and_bulk_events<'a>(
    event: impl Fn(&str) -> &'a serde_json::Value,
    data: impl Fn(&str) -> &'a serde_json::Value,
) {
    assert_eq!(data("fixture-extra-event-field"), &json!({"review_id":"r"}));
    assert_eq!(
        event("fixture-extra-event-field")["disposition"],
        "redacted"
    );
    assert_eq!(
        data("fixture-unknown-action"),
        &json!({"result_redacted":true,"reason":"unrecognized_event_variant"})
    );
    for (event_id, entity_id) in [
        ("fixture-bulk-prepare", "fixture-media_bulk_operation"),
        ("fixture-bulk-apply", "fixture-media_bulk_receipt"),
    ] {
        assert_eq!(data(event_id), &json!({}));
        assert_eq!(event(event_id)["body"]["entity_id"], entity_id);
        assert_eq!(event(event_id)["disposition"], "retained");
    }
}

#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn exporter_memory_stays_flat_with_ordered_rows_and_a_large_managed_inventory() {
    const MIB: u64 = 1024 * 1024;
    let (small, _) = Fixture::new("rss-small").peak_rss();
    let ordered_fixture = Fixture::new("rss-ordered");
    let inventory_fixture = Fixture::new("rss-inventory");
    let shared_fixture = Fixture::new("rss-shared");
    let (ordered, ordered_manifest) = ordered_fixture.peak_rss();
    let (inventory, inventory_manifest) = inventory_fixture.peak_rss();
    let (shared, shared_manifest) = shared_fixture.peak_rss();
    for (fixture, manifest, expected) in [
        (&ordered_fixture, &ordered_manifest, 800_005),
        (&inventory_fixture, &inventory_manifest, 1_005),
        (&shared_fixture, &shared_manifest, 1_005),
    ] {
        let files = fixture.inventory("output", &manifest["files"]);
        let messages = files
            .iter()
            .find(|file| file["path"] == "records/records--message.ndjson")
            .unwrap();
        assert_eq!(messages["record_count"], expected);
    }
    assert_eq!(
        inventory_manifest["managed_inventory"]["record_count"],
        72_052
    );
    let shared_entries = shared_fixture.inventory("output", &shared_manifest["managed_inventory"]);
    assert_eq!(
        shared_entries
            .iter()
            .filter(|entry| entry["source_locator"] == "objects/synthetic.txt")
            .count(),
        48_001
    );
    assert!(
        ordered <= small + 7 * MIB,
        "ordered rows grew RSS from {small} to {ordered}"
    );
    assert!(
        inventory <= small + 16 * MIB,
        "managed inventory grew RSS from {small} to {inventory}"
    );
    assert!(
        shared <= small + 16 * MIB,
        "shared file attribution grew RSS from {small} to {shared}"
    );
    assert!(
        [small, ordered, inventory, shared]
            .into_iter()
            .all(|peak| peak <= 64 * MIB)
    );
}
