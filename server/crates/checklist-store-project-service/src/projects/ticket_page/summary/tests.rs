use super::*;

#[test]
fn summary_keeps_row_presentation_and_drops_detail() {
    let original = json!({
        "id":"ticket","project_id":"project","key":"CL-10","title":"Measure ticket rows","revision":4,
        "kind":"bug","status_id":"active","status_name":"In Progress","status_category":"active",
        "readiness":"draft","triage_entered_at":"2026-12-06T01:00:00Z","epic_id":"epic",
        "planned_assignee":"human","archived":false,"active_attention":true,
        "status_reason":{"text":"Waiting for a decision","actor":"owner","at":"2026-12-06T00:00:00Z"},
        "tags":[{"id":"tag","name":"List","color":"blue","sort_order":4,"revision":2}],
        "prerequisite_blockers":[{"reason":"Private details"},{"reason":"Another blocker"}],
        "brief":"A match supplied by the full-ticket text predicate",
        "acceptance":[{"text":"Acceptance details"}],"notes":["A note"],
        "details":{"arbitrary":"data"},"history":["History"],"evidence":["Evidence"],
        "current_manifest_id":"manifest","active_attempt_id":"attempt",
        "waiting_for_resource":"capture window","active_progress":"Building the warm tree",
        "active_progress_truncated":true,
    });
    let result = compact(original.clone()).unwrap();
    assert_eq!(
        result,
        json!({
            "id":"ticket","project_id":"project","key":"CL-10","title":"Measure ticket rows","revision":4,
            "kind":"bug","status_id":"active","status_name":"In Progress","status_category":"active",
            "readiness":"draft","triage_entered_at":"2026-12-06T01:00:00Z","epic_id":"epic",
            "planned_assignee":"human","archived":false,"active_attention":true,
            "status_reason":{"text":"Waiting for a decision"},
            "tags":[{"id":"tag","name":"List","color":"blue"}],
            "prerequisite_blockers":[{"required":true,"satisfied":false}],
            "waiting_for_resource":"capture window","active_progress":"Building the warm tree",
            "active_progress_truncated":true,
        }),
    );
    assert_eq!(
        original["brief"],
        "A match supplied by the full-ticket text predicate"
    );
}

#[test]
fn legacy_status_reason_keeps_display_text_only() {
    let text = compact(json!({"status_reason":"Legacy status explanation"})).unwrap();
    assert_eq!(text["status_reason"], "Legacy status explanation");
    let metadata = compact(json!({
        "status_reason":{"text":{"details":"Imported blob"},"reason":"Legacy explanation","actor":"agent"}
    }))
    .unwrap();
    assert_eq!(
        metadata["status_reason"],
        json!({"reason":"Legacy explanation"})
    );
    let malformed = compact(json!({"status_reason":[{"reason":"Imported blob"}]})).unwrap();
    assert!(malformed.get("status_reason").is_none());
}

fn fixture(project: &str, prefix: &str, index: usize, brief_len: usize) -> Value {
    let body = "a".repeat(brief_len);
    let mut row = json!({
        "id":format!("00000000-0000-4000-8000-{index:012}"),"project_id":project,
        "key":format!("{prefix}-{}",index+1),"title":"A synthetic ticket title for list measurement","revision":6,
        "status_id":"00000000-0000-4000-8000-000000111111","status_name":"Queued","status_category":"queued",
        "priority":"normal","kind":"task","readiness":"ready","effective_readiness":"ready",
        "tags":[{"id":"00000000-0000-4000-8000-000000222222","name":"Build","color":"blue","revision":1}],
        "epic_id":"00000000-0000-4000-8000-000000333333","active_attention":false,
        "created_at":"2026-12-05T22:01:00+00:00","updated_at":"2026-12-06T00:13:00+00:00","order":index,
        "archived":false,"trashed":false,"prerequisite_blockers":[],
        "note_count":3,"attachment_count":1,"request_count":0,
        "brief":body,"body":body,"acceptance":[{"text":"b".repeat(340)}],
        "starter_fields":{"intent":"c".repeat(110)},"current_manifest_id":"manifest"
    });
    if index.is_multiple_of(5) {
        row["triage_id"] = json!("00000000-0000-4000-8000-000000444444");
        row["triage_name"] = json!("A Triage plan");
        row["triage_entered_at"] = json!("2026-12-05T23:12:00+00:00");
        row["orchestrator_display"] = json!("Codex");
        row["status_reason"] = json!({"text":"Waiting on the check","actor":"agent"});
        row["planned_assignee"] = json!("agent");
        row["assignee_display"] = json!("Codex");
        row["holder_display"] = json!("Codex");
    }
    row
}

#[test]
fn synthetic_first_pages_are_under_one_kib_per_row() {
    for (name, project, prefix, first_brief_len, brief_len) in [
        (
            "Checklist",
            "00000000-0000-4000-8000-000000000001",
            "CL",
            1800,
            1800,
        ),
        (
            "Heir to the Darklord",
            "00000000-0000-4000-8000-000000000002",
            "HTTD",
            16_350,
            2050,
        ),
    ] {
        let brief_sizes =
            std::iter::once(first_brief_len).chain(std::iter::repeat_n(brief_len, 49));
        let (before, after, max_before, max_after) = measure_page(project, prefix, brief_sizes);
        println!(
            "{name}: 50 rows, {before} -> {after} bytes, max {max_before} -> {max_after} bytes"
        );
        assert!(after < before / 5);
        assert!(max_after < 1024);
    }
}

fn measure_page(
    project: &str,
    prefix: &str,
    brief_sizes: impl Iterator<Item = usize>,
) -> (usize, usize, usize, usize) {
    let mut before = 0;
    let mut after = 0;
    let mut max_before = 0;
    let mut max_after = 0;
    for (index, size) in brief_sizes.enumerate() {
        let full = fixture(project, prefix, index, size);
        let full_bytes = serde_json::to_vec(&full).unwrap().len();
        let summary_bytes = serde_json::to_vec(&compact(full).unwrap()).unwrap().len();
        before += full_bytes;
        after += summary_bytes;
        max_before = max_before.max(full_bytes);
        max_after = max_after.max(summary_bytes);
    }
    (before, after, max_before, max_after)
}

/// The caps on an active attempt's row text: a 200-byte wait, a 200-character progress
/// preview (at most 4 UTF-8 bytes each) and their keys with the truncation flag.
const ACTIVE_TEXT_BYTES: usize = 200 + 200 * 4 + 96;

/// CL-734: a row without an active attempt keeps the 1 KiB budget; the active attempt's
/// wait and progress preview add at most their capped text to it.
#[test]
fn active_attempt_text_adds_only_its_bounded_preview() {
    let mut row = fixture("00000000-0000-4000-8000-000000000001", "CL", 0, 1800);
    let size = |row: &Value| {
        serde_json::to_vec(&compact(row.clone()).unwrap())
            .unwrap()
            .len()
    };
    let idle = size(&row);
    row["waiting_for_resource"] = json!("w".repeat(200));
    row["active_progress"] = json!("\u{1F600}".repeat(200));
    row["active_progress_truncated"] = json!(true);
    let active = size(&row);
    println!("active attempt text: {idle} -> {active} bytes");
    assert!(idle < 1024);
    assert!(active - idle <= ACTIVE_TEXT_BYTES);
}
