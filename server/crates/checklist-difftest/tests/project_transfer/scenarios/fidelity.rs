use super::*;

async fn import(c: &Case, document: &Value, format: &str) -> (Value, Value) {
    c.stages.set(Some(serde_json::to_vec(document).unwrap()));
    let mut request = args("portable-round-trip");
    request["source_format"] = json!(format);
    let preview = c.successful(Method::Preview, &request).await;
    let result = c
        .successful(Method::Commit, &commit(request, &preview))
        .await;
    (
        preview,
        c.receipt(&result["receipt_id"], PROJECT).await.unwrap(),
    )
}

fn archived<'a>(receipt: &'a Value, family: &str, id: &str) -> &'a Value {
    &receipt["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["source_family"] == family && row["source_id"] == id)
        .unwrap_or_else(|| panic!("missing {family}/{id} in the import archive"))["payload"]
}

#[checklist_test_pg::pg_test]
async fn legacy_prerequisite_survives_a_colliding_task_source_id() {
    const LEGACY_REF: &str = "legacy:prerequisite-42";
    let mut source: Value = serde_json::from_slice(SOURCE).unwrap();
    source["task"].as_array_mut().unwrap().push(json!({
        "id":LEGACY_REF, "key":"SRC-2", "title":"Colliding source task",
        "epic_id":"source-epic", "status_id":"source-status"
    }));
    source["relation"] = json!([{
        "id":"unresolved-edge", "source_task_id":"source-task",
        "target_legacy_ref":LEGACY_REF,
        "relation":"depends_on", "state":"unresolved", "required":true
    }]);
    let origin = Case::new().await;
    import(&origin, &source, "checklist-project/1").await;
    let first = origin.successful(Method::Export, &json!({})).await;
    let target = async |c: &Case| {
        sqlx::query_scalar::<_, String>(
            "SELECT target_task_id::text FROM checklist.relations WHERE project_id=$1",
        )
        .bind(PROJECT)
        .fetch_one(&c.fixture.pool)
        .await
        .unwrap()
    };
    let placeholder = target(&origin).await;
    let check = |document: &Value| {
        let relation = &document["relation"][0];
        assert_eq!(relation["target_legacy_ref"], LEGACY_REF);
        assert!(relation.get("target_task_id").is_none());
        assert_eq!(relation["state"], "unresolved");
        assert_eq!(relation["required"], true);
        let source = document["task"]
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["title"] == "Synthetic imported task")
            .unwrap();
        assert_eq!(relation["source_task_id"], source["id"]);
    };
    check(&first);
    assert!(placeholder.starts_with("unresolved:"));
    // Earlier server archives also carried the SQL placeholder as a target ID.
    let mut legacy = first.clone();
    legacy["relation"][0]["target_task_id"] = json!(&placeholder);
    for document in [&first, &legacy] {
        let destination = Case::new().await;
        import(&destination, document, "checklist-project/1").await;
        let second = destination.successful(Method::Export, &json!({})).await;
        check(&second);
        assert_eq!(target(&destination).await, placeholder);
    }
}

#[checklist_test_pg::pg_test]
async fn historical_signatures_survive_preview_receipt_and_export() {
    let c = Case::new().await;
    let doc = json!({"format":"synthetic-media/5", "items":[], "verdict_exports":[{
        "format":"direction-verdicts", "version":1, "payload":{
            "take":"take-1", "round":1, "directions":{"north":{
                "signature":"legacy:abc", "proof":{"signature":"legacy:inspection"}
            }},
            "owner_proof":{"signature":"synthetic-proof-signature","proof_id":"synthetic-proof-id"}
        }
    }]});
    let (preview, receipt) = import(&c, &doc, "synthetic-media/5").await;
    let export = c.successful(Method::Export, &json!({})).await;
    assert_eq!(
        preview["canonical_bundle"]["source_envelope"]["verdict_exports"][0]["payload"]["directions"]
            ["north"]["signature"],
        "legacy:abc"
    );
    assert_eq!(
        archived(&receipt, "verdict_exports", "/verdict_exports/0/0")["directions"]["north"]["signature"],
        "legacy:abc"
    );
    assert!(has(
        &export["import_record"],
        "signature",
        &json!("legacy:abc")
    ));
    assert!(has(
        &preview["canonical_bundle"]["records"],
        "signature",
        &json!("legacy:abc")
    ));
    for value in [preview, receipt, export] {
        assert!(has(&value, "signature", &json!("legacy:inspection")));
        let serialized = value.to_string();
        assert!(!serialized.contains("synthetic-proof-signature"));
        assert!(!serialized.contains("synthetic-proof-id"));
    }
}

#[checklist_test_pg::pg_test]
async fn large_mapping_refusal_commits_and_replays() {
    let c = Case::new().await;
    let mut source: Value = serde_json::from_slice(SOURCE).unwrap();
    let tasks = source["task"].as_array_mut().unwrap();
    tasks.extend((0..300).flat_map(|index| {
        let id = format!("{index:04}{}", "x".repeat(500));
        let task = json!({"id":id, "title":"Repeated identity", "epic_id":"source-epic"});
        [task.clone(), task]
    }));
    c.stages.set(Some(serde_json::to_vec(&source).unwrap()));
    let request = args("large-mapping-refusal");
    let preview = c.successful(Method::Preview, &request).await;
    let blockers = preview["blockers"].as_array().unwrap();
    assert_eq!(blockers.len(), 300);
    assert!(serde_json::to_vec(blockers).unwrap().len() > 128 * 1024);
    let command = commit(request, &preview);
    let signed = sign_command(&c.fixture, Method::Commit.name(), Some(PROJECT), &command).await;
    let accepted = c.submit(Method::Commit, &command, &signed).await;
    let finished = c.finish(Method::Commit, &signed, accepted).await;
    let ReceiptOutcome::Operation(operation) = &finished.outcome else {
        panic!("expected operation");
    };
    let OperationState::Failed(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(body)),
    }) = &operation.state
    else {
        panic!("expected durable inline refusal, got {:?}", operation.state)
    };
    assert_eq!(code, "IMPORT_MAPPING_REQUIRED");
    assert_eq!(body["blocker_count"], 300);
    assert_eq!(body["preview_digest"], preview["preview_digest"]);
    assert_eq!(c.submit(Method::Commit, &command, &signed).await, finished);
    assert_eq!(c.tickets().await, 0);
}

async fn portable_fixture() -> Case {
    let c = Case::new().await;
    let origin: Value = serde_json::from_slice(SOURCE).unwrap();
    import(&c, &origin, "checklist-project/1").await;
    sqlx::raw_sql(include_str!("../../../fixtures/3Hc/portable.sql"))
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    c
}

#[checklist_test_pg::pg_test]
async fn portable_families_match_swift_and_survive_reexport() {
    let c = portable_fixture().await;
    let portable = c.successful(Method::Export, &json!({})).await;
    let expected: Value =
        serde_json::from_str(include_str!("../../../fixtures/3Hc/portable.json")).unwrap();
    check_portable_parity(&portable, &expected);
    check_inert_reexport(&portable, &expected).await;
}

fn check_portable_parity(portable: &Value, expected: &Value) {
    let mut selected = serde_json::Map::new();
    for (family, fields) in expected.as_object().unwrap() {
        let rows = portable[family]
            .as_array()
            .unwrap_or_else(|| panic!("missing {family}"));
        let row = rows
            .iter()
            .find(|row| row["id"] == fields["id"])
            .unwrap_or_else(|| panic!("missing {family}/{}", fields["id"]));
        assert!(row.get("details").is_none());
        assert!(row.get("payload_id").is_none());
        assert!(row.get("signature").is_none() || family == "media_review_type");
        let fields = fields
            .as_object()
            .unwrap()
            .keys()
            .map(|field| (field.clone(), row[field].clone()));
        selected.insert(family.clone(), Value::Object(fields.collect()));
    }
    let selected = Value::Object(selected);
    assert_eq!(selected, *expected);
    assert_eq!(portable["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(portable["session"].as_array().unwrap().len(), 1);
    assert_eq!(portable["storage_job"].as_array().unwrap().len(), 2);
    assert_eq!(portable["storage_hold"].as_array().unwrap().len(), 1);
    assert_eq!(portable["session"][0]["project_ids"], json!([PROJECT]));
    assert_eq!(
        portable["media_capture"],
        json!({
            "format":1, "staging_bytes_included":false, "ownership":"committed_only",
            "uncommitted_import_job_ids":["portable-import"]
        })
    );
    assert!(portable["events"].as_array().unwrap().iter().all(|event| {
        let fields = event.as_object().unwrap();
        fields.len() == 6
            && ["id", "entity_id", "actor", "kind", "occurred_at", "data"]
                .iter()
                .all(|key| fields.contains_key(*key))
    }));
    let raw = portable.to_string();
    for marker in [
        "private-session-field",
        "private-workspace-binding",
        "private-owner-proof",
        "out-of-scope-session",
        "out-of-scope-profile",
        "nonportable-job",
        "nonportable-hold",
    ] {
        assert!(!raw.contains(marker), "{marker}");
    }
    println!("3Hc portable {selected}");
}

async fn check_inert_reexport(portable: &Value, expected: &Value) {
    let destination = Case::new().await;
    let (_, receipt) = import(&destination, portable, "checklist-project/1").await;
    let again = destination.successful(Method::Export, &json!({})).await;
    let records = &again["import_record"];
    for (family, expected) in expected.as_object().unwrap() {
        let id = expected["id"].as_str().unwrap();
        let source = portable[family]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(archived(&receipt, family, id), source);
        assert!(
            records
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["source_family"] == *family
                    && row["source_id"] == id
                    && row["payload"] == *source),
            "{family}/{id}"
        );
    }
    for family in [
        "task_session",
        "profiles",
        "triage_membership_exit",
        "manifest",
        "media_review_type",
        "storage_hold",
        "storage_job",
    ] {
        assert_eq!(again[family], json!([]), "{family} must remain inert");
    }
}

#[checklist_test_pg::pg_test]
async fn portable_export_requires_the_media_holds_recorded_original() {
    let c = portable_fixture().await;
    let original = json!({"sha256":"bb".repeat(32), "size":10, "owner_kind":"media_intake"});
    for (field, value) in [("sha256", None), ("size", None), ("size", Some(json!(11)))] {
        assert_invalid_media_hold_refused(&c, &original, field, value).await;
    }
}

async fn assert_invalid_media_hold_refused(
    c: &Case,
    original: &Value,
    field: &str,
    value: Option<Value>,
) {
    let mut details = original.clone();
    if let Some(value) = value {
        details[field] = value;
    } else {
        details.as_object_mut().unwrap().remove(field);
    }
    sqlx::query(
        "UPDATE checklist.storage_holds SET details=$2 WHERE project_id=$1 AND id='portable-hold'",
    )
    .bind(PROJECT)
    .bind(details)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let ReceiptOutcome::Operation(operation) = c.command(Method::Export, &json!({})).await.outcome
    else {
        panic!("expected an export operation")
    };
    assert!(
        matches!(operation.state, OperationState::Failed(Terminal::Failure { code, .. })
            if code == "MEDIA_CAPTURE_INCOMPLETE"),
        "export must refuse an invalid recorded {field} with MEDIA_CAPTURE_INCOMPLETE"
    );
}
