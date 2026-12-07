use crate::move_export::fixture::Fixture;

#[test]
fn refuses_unsafe_paths_in_retired_media_descriptors() {
    Fixture::new("media-descriptor-traversal").refuses("output", "unsafe descriptor relative_path");
}

#[test]
fn refuses_an_inline_media_reply_with_different_descriptor_paths() {
    Fixture::new("media-inline-path-mismatch").refuses(
        "output",
        "media deletion first reply differs from active descriptor pages",
    );
}

#[test]
fn refuses_an_inline_media_reply_with_different_descriptor_representations() {
    Fixture::new("media-inline-representation-mismatch").refuses(
        "output",
        "media deletion first reply differs from active descriptor pages",
    );
}

#[test]
fn refuses_a_graph_receipt_with_no_objects_member() {
    Fixture::new("media-graph-missing-objects")
        .refuses("output", "settled deletion receipt is missing objects");
}

#[test]
fn refuses_a_paged_receipt_with_inline_objects() {
    Fixture::new("media-paged-inline-objects")
        .refuses("output", "paged deletion receipt contains inline objects");
}

#[test]
fn refuses_a_graph_receipt_without_its_original_cleanup_state() {
    Fixture::new("media-graph-missing-cleanup-state").refuses(
        "output",
        "media graph first reply lacks its original cleanup state",
    );
}

#[test]
fn refuses_an_inline_first_reply_without_its_original_cleanup_state() {
    Fixture::new("media-inline-missing-cleanup-state").refuses(
        "output",
        "media deletion first reply lacks its original cleanup state",
    );
}

#[test]
fn requires_the_exact_inline_deletion_audit() {
    for case in [
        "media-inline-kept-removed",
        "media-inline-kept-substituted",
        "media-inline-kept-reordered",
        "media-inline-reason-changed",
        "media-inline-timing-changed",
    ] {
        Fixture::new(case).refuses(
            "output",
            "media deletion first reply differs from receipt audit",
        );
    }
}

#[test]
fn keeps_each_historical_inline_reply_shape_without_rewriting_it() {
    for (case, kept) in [
        ("media-inline-legacy-kept", Some(serde_json::json!([]))),
        ("media-inline-legacy-kept-missing", None),
    ] {
        let fixture = Fixture::new(case);
        fixture.succeeds("output");
        let results = fixture.rows("output", "commands--retained");
        let reply = &results
            .iter()
            .find(|row| row["body"]["result"]["byte_deletion_receipt_id"] == "fixture-receipt")
            .unwrap()["body"]["result"];
        assert_eq!(reply.get("kept_attachments"), kept.as_ref());
        let jobs = fixture.rows("output", "records--storage_job");
        let audit = &jobs
            .iter()
            .find(|row| row["key"][0] == "fixture-receipt")
            .unwrap()["body"]["data"]["deletion"];
        assert!(audit.get("kept_attachments").is_none());
    }
    for case in [
        "media-inline-legacy-kept-extra",
        "media-inline-legacy-kept-null",
        "media-inline-explicit-kept-missing",
        "media-inline-null-kept-audit",
    ] {
        Fixture::new(case).refuses(
            "output",
            "media deletion first reply differs from receipt audit",
        );
    }
}

#[test]
fn refuses_an_inline_first_reply_with_a_changed_cleanup_state() {
    for case in [
        "media-inline-fresh-state-mismatch",
        "media-inline-advanced-state-mismatch",
    ] {
        Fixture::new(case).refuses(
            "output",
            "media deletion first reply has a different initial cleanup state",
        );
    }
}

#[test]
fn refuses_first_reply_files_without_complete_reasons() {
    for case in [
        "media-inline-file-missing-reason",
        "media-inline-file-missing-reasons",
        "media-graph-file-missing-reasons",
    ] {
        Fixture::new(case).refuses("output", "invalid media deletion first reply file");
    }
}

#[test]
fn refuses_a_retired_graph_reply_when_a_page_has_no_initial_files() {
    Fixture::new("media-retired-missing-initial-files")
        .refuses("output", "media graph descriptor page lacks initial files");
}

#[test]
fn refuses_a_nonempty_graph_receipt_without_active_descriptor_pages() {
    Fixture::new("media-graph-inline-objects").refuses(
        "output",
        "nonempty graph receipt requires active descriptor pages",
    );
}

#[test]
fn preserves_a_retained_descriptor_for_an_unavailable_representation() {
    let fixture = Fixture::new("media-unavailable-descriptor");
    fixture.succeeds("output");
    let records = fixture.rows("output", "records--storage_job");
    let page = records
        .iter()
        .find(|row| row["body"]["data"]["cause"] == "descriptor_page")
        .unwrap();
    let object = &page["body"]["data"]["objects"][0];
    assert!(object.get("relative_path").is_none());
    assert!(object.get("stored_path").is_none());
    assert_eq!(object["state"], "retained");
    assert_eq!(object["representation"], "original");
}
