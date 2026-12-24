use super::RelatedCaller;
use super::input::{build_signals, cursor_scope, parse_query};
use checklist_store_projects::cursor_token::{open_offset, seal_offset};
use serde_json::json;
use uuid::Uuid;

#[test]
fn parse_query_rejects_empty_and_invalid_inputs() {
    assert!(parse_query(&json!({})).is_err());
    assert!(parse_query(&json!({"title": "   "})).is_err());
    assert!(parse_query(&json!({"title": "ok", "limit": 0})).is_err());
    assert!(parse_query(&json!({"title": "ok", "limit": 51})).is_err());
    assert!(parse_query(&json!({"title": "ok", "include_archived": "yes"})).is_err());
    let ok = parse_query(
        &json!({"title": "Deduplicate tickets", "limit": 15, "include_archived": true}),
    )
    .unwrap();
    assert_eq!(ok.limit, 15);
    assert!(ok.include_archived);
}

#[test]
fn build_signals_extracts_keys_paths_and_fts_queries() {
    let q = parse_query(&json!({
        "title": "Follow up on cl-654 reservation overlap",
        "keys": ["CL-655"],
        "paths": ["server/crates/checklist-store-tickets/src/relations.rs"]
    }))
    .unwrap();
    let sig = build_signals(&q, None, "CL");
    assert!(sig.explicit_keys.contains(&"CL-654".to_owned()));
    assert!(sig.explicit_keys.contains(&"CL-655".to_owned()));
    assert!(sig.path_tokens.contains("relations"));
    assert!(sig.fts_english.contains(" OR "));
}

#[test]
fn cursor_scope_rejects_different_caller_grant_or_archive_mode() {
    let key = [9u8; 32];
    let caller_a = RelatedCaller {
        session_id: "sess-a",
        generation: 1,
        grant_generation: 1,
        authority_epoch: 1,
        server_id: Uuid::nil(),
        incarnation: Uuid::nil(),
        owner: false,
    };
    let caller_b = RelatedCaller {
        session_id: "sess-b",
        ..caller_a
    };
    let q1 = parse_query(&json!({"title": "cursor reset", "include_archived": false})).unwrap();
    let q2 = parse_query(&json!({"title": "cursor reset", "include_archived": true})).unwrap();
    let tok = seal_offset(&key, &cursor_scope(caller_a, "proj-1", &q1), 10).unwrap();
    assert_eq!(
        open_offset(&key, &cursor_scope(caller_a, "proj-1", &q1), &tok).unwrap(),
        10
    );
    assert!(open_offset(&key, &cursor_scope(caller_b, "proj-1", &q1), &tok).is_err());
    assert!(open_offset(&key, &cursor_scope(caller_a, "proj-2", &q1), &tok).is_err());
    assert!(open_offset(&key, &cursor_scope(caller_a, "proj-1", &q2), &tok).is_err());
}
