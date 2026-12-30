use crate::{
    ActivityCursorCodec, PeopleScope, PeopleWindow,
    activity_page::{
        CursorState, PageBuildSpec, build_activity_page, decode_cursor, encode_cursor,
    },
    is_people_kind,
};
use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_core::Error;
use checklist_store_workspace_queries::{ActivityAnchor, ActivityEventRow, SelectionAudience};
use checklist_wire_people::decode_workspace_activity;
use serde_json::{Value, json};

struct TestCodec;

impl ActivityCursorCodec for TestCodec {
    fn open(&self, normalized_scope: &Value, _now: i64, token: &str) -> Result<Vec<u8>, Error> {
        let raw: Vec<u8> = token
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                std::str::from_utf8(pair)
                    .ok()
                    .and_then(|s| u8::from_str_radix(s, 16).ok())
            })
            .collect::<Option<_>>()
            .ok_or(Error::CursorReset)?;
        raw.strip_prefix(format!("{normalized_scope}|").as_bytes())
            .map(<[u8]>::to_vec)
            .ok_or(Error::CursorReset)
    }

    fn seal(&self, normalized_scope: &Value, _now: i64, payload: &[u8]) -> Result<String, Error> {
        use std::fmt::Write;
        let mut token = String::new();
        for byte in format!("{normalized_scope}|")
            .bytes()
            .chain(payload.iter().copied())
        {
            write!(&mut token, "{byte:02x}").map_err(|_| Error::Conflict)?;
        }
        Ok(token)
    }
}

fn sample_row(id: &str, seq: i64, reason: Option<&str>) -> ActivityEventRow {
    ActivityEventRow {
        id: id.to_owned(),
        project_id: "proj-a".to_owned(),
        kind: "ticket_updated".to_owned(),
        created_at: "2026-12-26T10:00:00Z".to_owned(),
        cursor_at: "2026-12-26 10:00:00+00".to_owned(),
        seq,
        reason: reason.map(str::to_owned),
        task_id: Some("task-1".to_owned()),
    }
}

#[test]
fn recognizes_people_read_kinds_and_ticket_slice_visibility() {
    assert!(is_people_kind(ReadKind::Roster));
    assert!(is_people_kind(ReadKind::Agents));
    assert!(is_people_kind(ReadKind::Received));
    assert!(is_people_kind(ReadKind::WorkspaceActivity));
    assert!(!is_people_kind(ReadKind::WorkspaceOverview));

    let query = ReadQuery::parse(ReadKind::WorkspaceActivity, Some("limit=25&text=done")).unwrap();
    let scope = PeopleScope {
        kind: ReadKind::WorkspaceActivity,
        audience: SelectionAudience::Browser,
        project: None,
        session: None,
        ids: &["p1", "p2"],
        has_grants: true,
        ticket_ids: vec!["p1"],
        query: &query,
    };
    assert!(scope.can_read_tickets("p1"));
    assert!(!scope.can_read_tickets("p2"));
    assert!(!scope.allow_archived());
    assert_eq!(
        PeopleWindow {
            offset: 0,
            limit: 25
        }
        .fetch(),
        26
    );
}

#[test]
fn activity_cursor_round_trips_and_rejects_malformed_or_invalid_anchors() {
    let after_state = CursorState {
        head: 500,
        basis: "visible".into(),
        total: Some(12),
        after: Some(ActivityAnchor {
            occurred_at: "2026-12-26 10:00:00+00".into(),
            seq: 420,
        }),
        before: None,
    };
    assert_eq!(decode_cursor(&encode_cursor(&after_state).unwrap()).unwrap(), after_state);
    let before_state = CursorState {
        after: None,
        before: Some(ActivityAnchor {
            occurred_at: "2026-12-26 10:00:00+00".into(),
            seq: 421,
        }),
        ..after_state
    };
    assert_eq!(decode_cursor(&encode_cursor(&before_state).unwrap()).unwrap(), before_state);

    for bad in [
        b"[]".as_slice(),
        br#"[0,"visible",12,{"occurred_at":"2026-12-26 10:00:00+00","seq":10},null]"#,
        br#"[500,"",12,{"occurred_at":"2026-12-26 10:00:00+00","seq":10},null]"#,
        br#"[500,"visible",null,{"occurred_at":"2026-12-26 10:00:00+00","seq":10},null]"#,
        br#"[500,"visible",-1,{"occurred_at":"2026-12-26 10:00:00+00","seq":10},null]"#,
        br#"[500,"visible",12,null,null]"#,
        br#"[500,"visible",12,{"occurred_at":"2026-12-26 10:00:00+00","seq":10},{"occurred_at":"2026-12-26 10:00:00+00","seq":11}]"#,
        br#"[500,"visible",12,{"occurred_at":"","seq":10},null]"#,
        br#"[500,"visible",12,null,{"occurred_at":"2026-12-26 10:00:00+00","seq":0}]"#,
        b"not-json",
    ] {
        assert!(matches!(decode_cursor(bad), Err(Error::CursorReset)));
    }
}

fn sample_spec(cap: usize, total: i64, has_more: bool, has_prev: bool) -> PageBuildSpec<'static> {
    PageBuildSpec {
        project: None,
        state: CursorState {
            head: 103,
            basis: "stable".into(),
            total: None,
            after: None,
            before: None,
        },
        now: 1_766_760_000,
        limit: 5,
        total,
        has_more,
        has_prev,
        cap,
    }
}

#[test]
fn activity_page_resumes_after_last_emitted_row_on_byte_limit() {
    let norm = json!([
        "workspace-activity-v2",
        "browser",
        null,
        "",
        5,
        1,
        1,
        ["proj-a"]
    ]);
    let rows = vec![
        sample_row("e1", 103, Some(&"a".repeat(200))),
        sample_row("e2", 102, Some(&"b".repeat(200))),
        sample_row("e3", 101, Some(&"c".repeat(200))),
    ];
    let spec = sample_spec(1100, 3, false, false);
    let page = build_activity_page(&spec, &norm, &TestCodec, rows.clone()).unwrap();
    assert!(page.rows.len() < 3 && !page.rows.is_empty());
    assert!(page.has_more);
    assert!(page.previous_cursor.is_none());
    let next_token = page.next_cursor.as_deref().unwrap();
    let next_state = decode_cursor(&TestCodec.open(&norm, spec.now, next_token).unwrap()).unwrap();
    assert_eq!(next_state.head, 103);
    assert_eq!(next_state.basis, spec.state.basis);
    assert_eq!(next_state.total, Some(3));
    assert_eq!(
        next_state.after,
        Some(rows[page.rows.len() - 1].anchor())
    );
    assert_eq!(next_state.before, None);

    // Decodes cleanly through the portable Wasm/wire decoder
    let body = json!({"data": page}).to_string();
    let scope = json!({"allowed_projects": ["proj-a"]}).to_string();
    assert!(decode_workspace_activity(&body, &scope).is_ok());

    // Cap too tight for even one row returns ResultTooLarge
    let tiny = PageBuildSpec { cap: 200, ..spec };
    assert!(matches!(
        build_activity_page(&tiny, &norm, &TestCodec, rows),
        Err(Error::ResultTooLarge)
    ));
}

#[test]
fn activity_page_seals_before_cursor_when_has_prev_is_true() {
    let norm = json!(["workspace-activity-v2", "browser", null, "", 5, 1, 1, ["proj-a"]]);
    let rows = vec![
        sample_row("e1", 103, Some("newer")),
        sample_row("e2", 102, Some("older")),
    ];
    let spec = sample_spec(4096, 4, true, true);
    let page = build_activity_page(&spec, &norm, &TestCodec, rows.clone()).unwrap();
    let prev_tok = page.previous_cursor.as_deref().unwrap();
    let prev_state = decode_cursor(&TestCodec.open(&norm, spec.now, prev_tok).unwrap()).unwrap();
    assert_eq!(prev_state.before, Some(rows[0].anchor()));
    assert_eq!(prev_state.after, None);
    let next_tok = page.next_cursor.as_deref().unwrap();
    let next_state = decode_cursor(&TestCodec.open(&norm, spec.now, next_tok).unwrap()).unwrap();
    assert_eq!(next_state.after, Some(rows[1].anchor()));
    assert_eq!(next_state.before, None);
}

#[test]
fn work_cursor_requires_a_positive_offset_and_snapshot() {
    use crate::agents::work_position;
    assert_eq!(work_position(None).unwrap(), (0, None));
    assert_eq!(
        work_position(Some(br#"[2,"snapshot"]"#)).unwrap(),
        (2, Some("snapshot".to_owned()))
    );
    for bad in [br#"[0,"s"]"#.as_slice(), br#"[-1,"s"]"#, br#"[2,""]"#, b"2"] {
        assert!(matches!(work_position(Some(bad)), Err(Error::CursorReset)));
    }
}
