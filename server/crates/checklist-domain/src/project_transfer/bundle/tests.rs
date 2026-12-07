use super::*;

fn stage(doc: Value, files: Vec<StagedFile>) -> Stage {
    Stage {
        document: serde_json::to_vec(&doc).unwrap(),
        files,
    }
}

#[test]
fn selected_source_layout_and_file_proof_affect_review() {
    let doc = json!({
        "format":"synthetic-board/1",
        "items":[{"id":"task-1","key":"S-1","aliases":["Legacy"],"original":"files/original.txt"},
                 {"id":"task-2","key":"s-1","state":"review","depends_on":["absent"]}],
        "verdict_exports":[{"format":"keyed-verdicts","version":1,"payload":{"task-1":{"review":"pass"}}}],
    });
    let missing = Bundle::read(stage(doc.clone(), Vec::new()), "synthetic-board/1").unwrap();
    assert!(
        missing
            .blockers
            .iter()
            .any(|reason| reason == "duplicate_alias:s-1")
    );
    assert!(
        missing
            .diagnostics
            .iter()
            .any(|entry| entry["code"] == "unresolved_relation")
    );
    assert_eq!(
        missing
            .entries
            .iter()
            .filter(|row| row.family == "verdict_exports")
            .count(),
        1
    );
    assert_eq!(
        missing.files[0].review()["availability"],
        "unavailable_or_pruned"
    );
    let verified = Bundle::read(
        stage(
            doc,
            vec![StagedFile {
                path: "files/original.txt".into(),
                sha256: sha256(b"fixture"),
                size: 7,
            }],
        ),
        "synthetic-board/1",
    )
    .unwrap();
    assert_ne!(verified.source_hash, missing.source_hash);
    assert_eq!(verified.files[0].review()["availability"], "available");
}

#[test]
fn unsafe_paths_and_unexpected_stage_entries_cannot_select_bytes() {
    let doc = json!({"format":"synthetic-client/1","items":[{"id":"source","path":"../unsafe"}]});
    let bundle = Bundle::read(stage(doc.clone(), Vec::new()), "synthetic-client/1").unwrap();
    assert!(bundle.files.is_empty());
    assert!(bundle.document["items"][0].get("path").is_none());
    let result = Bundle::read(
        stage(
            doc,
            vec![StagedFile {
                path: "../unsafe".into(),
                sha256: sha256(b"fixture"),
                size: 7,
            }],
        ),
        "synthetic-client/1",
    );
    assert_eq!(result.unwrap_err(), "IMPORT_SHAPE_INVALID");
    let nul = stage(
        json!({"format":"synthetic-client/1","items":[{"id":"source","detail":"a\0b"}]}),
        Vec::new(),
    );
    assert_eq!(
        Bundle::read(nul, "synthetic-client/1").unwrap_err(),
        "IMPORT_SHAPE_INVALID"
    );
}

#[test]
fn json_number_project_import_admits_retained_source_fields() {
    type NumberCase<'a> = (String, bool, Option<&'a str>, bool, Option<&'a str>);
    let fixture = include_str!("../../../../checklist-api-base/tests/fixtures/json-numbers.json");
    let cases: Vec<NumberCase<'_>> = serde_json::from_str(fixture).unwrap();
    let exact = serde_json::from_str::<Value>("1.00").unwrap()
        != serde_json::from_str::<Value>("1.0").unwrap();
    for (token, accepted, _, _, spelling) in cases {
        let document = format!(
            r#"{{"format":"checklist-project","schema_version":1,"project":{{"detail":[{token}]}}}}"#
        );
        let stage = Stage {
            document: document.into_bytes(),
            files: Vec::new(),
        };
        let result = Bundle::read(stage, "checklist-project/1");
        if !accepted {
            assert_eq!(result.unwrap_err(), "IMPORT_SHAPE_INVALID", "{token}");
            continue;
        }
        let retained = exact.then_some(spelling.unwrap_or(&token));
        assert_retained_number(&result.unwrap(), &token, retained);
    }
}

fn assert_retained_number(bundle: &Bundle, token: &str, retained: Option<&str>) {
    let detail = &bundle.document["project"]["detail"];
    assert_eq!(&bundle.entries[0].payload["detail"], detail);
    let decoded: Value = serde_json::from_str(&format!("[{token}]")).unwrap();
    assert_eq!(detail, &decoded, "{token}");
    if let Some(retained) = retained {
        assert_eq!(detail.to_string(), format!("[{retained}]"), "{token}");
    }
}
