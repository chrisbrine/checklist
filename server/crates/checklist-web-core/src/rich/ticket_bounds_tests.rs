use super::ticket_replies_tests::{
    BATCH_SCOPE, DEMO_SCOPE, NOTE_SCOPE, SUB_SCOPE, TASK_SCOPE, TRIAGE_SCOPE,
};
use super::*;
use serde_json::{Value, json};

#[test]
fn duplicate_ids_are_rejected_across_pages_and_nested_lists() {
    let mut stays: Value =
        serde_json::from_str(include_str!("../../tests/ticket-replies/triage-stays.json")).unwrap();
    stays["data"]["rows"][1]["id"] = stays["data"]["rows"][0]["id"].clone();
    assert!(decode_triage_stays(&stays.to_string(), TRIAGE_SCOPE).is_err());

    let mut deliv: Value = serde_json::from_str(include_str!(
        "../../tests/ticket-replies/note-deliveries.json"
    ))
    .unwrap();
    deliv["data"]["rows"][1]["id"] = deliv["data"]["rows"][0]["id"].clone();
    assert!(decode_note_deliveries(&deliv.to_string(), NOTE_SCOPE).is_err());

    let mut detail: Value = serde_json::from_str(include_str!(
        "../../tests/ticket-replies/ticket-detail.json"
    ))
    .unwrap();
    detail["data"]["item"]["summary"]["waits_ids"] = json!(["task-2", "task-2"]);
    assert!(decode_ticket_detail(&detail.to_string(), TASK_SCOPE).is_err());

    let mut note: Value =
        serde_json::from_str(include_str!("../../tests/ticket-replies/note-detail.json")).unwrap();
    let rev = note["data"]["item"]["revisions"][0].clone();
    note["data"]["item"]["revisions"] = json!([rev.clone(), rev]);
    assert!(decode_note_detail(&note.to_string(), NOTE_SCOPE).is_err());
}

#[test]
fn note_and_delivery_bounds_are_enforced() {
    let base_note: Value =
        serde_json::from_str(include_str!("../../tests/ticket-replies/note-detail.json")).unwrap();
    let mut too_many_revs = base_note.clone();
    too_many_revs["data"]["item"]["revisions"] = Value::Array(
        (0..101)
            .map(|i| {
                json!({"id":format!("r-{i}"),"kind":"correction","text":"t","content_json":null,
                    "author":"a","created_at":"2026-12-26T17:00:00Z"})
            })
            .collect(),
    );
    assert!(decode_note_detail(&too_many_revs.to_string(), NOTE_SCOPE).is_err());

    let mut too_many_blocks = base_note.clone();
    let blocks: Vec<Value> = (0..33)
        .map(|i| json!({"kind":"markdown","text":format!("b{i}")}))
        .collect();
    too_many_blocks["data"]["item"]["content_json"] =
        json!(json!({"schema_version":1,"blocks":blocks}).to_string());
    assert!(decode_note_detail(&too_many_blocks.to_string(), NOTE_SCOPE).is_err());

    let mut bad_json = base_note.clone();
    bad_json["data"]["item"]["content_json"] = json!("not-json");
    assert!(decode_note_detail(&bad_json.to_string(), NOTE_SCOPE).is_err());

    let mut bad_blocks = base_note;
    bad_blocks["data"]["item"]["content_json"] = json!(r#"{"blocks":"nope"}"#);
    assert!(decode_note_detail(&bad_blocks.to_string(), NOTE_SCOPE).is_err());

    let mut deliv: Value = serde_json::from_str(include_str!(
        "../../tests/ticket-replies/note-deliveries.json"
    ))
    .unwrap();
    deliv["data"]["rows"][0]["steps"] = Value::Array(
        (0..101)
            .map(|i| json!({"text":format!("s{i}"),"actor":null,"at":null}))
            .collect(),
    );
    assert!(decode_note_deliveries(&deliv.to_string(), NOTE_SCOPE).is_err());
}

#[test]
fn submission_bounds_are_enforced() {
    let base_sub: Value = serde_json::from_str(include_str!(
        "../../tests/ticket-replies/submission-detail.json"
    ))
    .unwrap();
    let mut checks = base_sub.clone();
    checks["data"]["item"]["checks"] = Value::Array(
        (0..201)
            .map(|i| json!({"name":format!("c{i}"),"result":"passed","detail":null}))
            .collect(),
    );
    assert!(decode_submission_detail(&checks.to_string(), SUB_SCOPE).is_err());

    let mut measures = base_sub.clone();
    measures["data"]["item"]["measures"] = Value::Array(
        (0..201)
            .map(|i| json!({"name":format!("m{i}"),"unit":null,"before":null,"after":null,"limit":null}))
            .collect(),
    );
    assert!(decode_submission_detail(&measures.to_string(), SUB_SCOPE).is_err());

    let mut files = base_sub.clone();
    files["data"]["item"]["files"] = Value::Array(
        (0..1001)
            .map(|i| json!({"attachment_id":null,"name":format!("f{i}.txt"),"version":null,"sha256":null,"availability":"available","role":null}))
            .collect(),
    );
    assert!(decode_submission_detail(&files.to_string(), SUB_SCOPE).is_err());

    let mut sources = base_sub.clone();
    sources["data"]["item"]["sources"] = Value::Array(
        (0..51)
            .map(|i| json!({"id":format!("src-{i}"),"project_id":"proj-demo","task_id":"task-1","submission_id":"sub-1","state":"completed","kind":"git_capture","result":null,"started_at":null,"finished_at":null,"facts":[]}))
            .collect(),
    );
    assert!(decode_submission_detail(&sources.to_string(), SUB_SCOPE).is_err());

    let mut facts = base_sub;
    facts["data"]["item"]["facts"] = Value::Array(
        (0..41)
            .map(|i| json!({"name":format!("f{i}"),"value":"v"}))
            .collect(),
    );
    assert!(decode_submission_detail(&facts.to_string(), SUB_SCOPE).is_err());
}

#[test]
fn health_triage_and_ticket_bounds_are_enforced() {
    let base_health: Value = serde_json::from_str(include_str!(
        "../../tests/ticket-replies/ticket-health.json"
    ))
    .unwrap();
    let mut warnings = base_health.clone();
    warnings["data"]["item"]["warnings"] = Value::Array(
        (0..101)
            .map(|i| json!({"text":format!("w{i}"),"actor":null,"at":null}))
            .collect(),
    );
    assert!(decode_ticket_health(&warnings.to_string(), TASK_SCOPE).is_err());

    let mut convs = base_health;
    convs["data"]["item"]["conversations"] = Value::Array(
        (0..101)
            .map(|_| {
                json!({"label":null,"provider":"claude","role":"implementer",
                    "lifecycle":"active","observation":"observed"})
            })
            .collect(),
    );
    assert!(decode_ticket_health(&convs.to_string(), TASK_SCOPE).is_err());

    let mut triages: Value =
        serde_json::from_str(include_str!("../../tests/ticket-replies/triages-page.json")).unwrap();
    triages["data"]["rows"][0]["member_count"] = json!("65");
    triages["data"]["rows"][0]["status_counts"] = Value::Array(
        (0..65)
            .map(|i| json!({"category":"queued","name":format!("s{i}"),"count":"1"}))
            .collect(),
    );
    assert!(decode_triages(&triages.to_string(), DEMO_SCOPE).is_err());

    let mut detail: Value = serde_json::from_str(include_str!(
        "../../tests/ticket-replies/ticket-detail.json"
    ))
    .unwrap();
    detail["data"]["item"]["summary"]["waits_ids"] =
        Value::Array((0..21).map(|i| json!(format!("t-{i}"))).collect());
    assert!(decode_ticket_detail(&detail.to_string(), TASK_SCOPE).is_err());

    let mut batch: Value =
        serde_json::from_str(include_str!("../../tests/ticket-replies/batch-detail.json")).unwrap();
    batch["data"]["item"]["members"] = json!([]);
    batch["data"]["item"]["more_members"] = json!("cursor_token");
    assert!(decode_batch_detail(&batch.to_string(), BATCH_SCOPE).is_err());
}
