use crate::{
    ActivityCursorCodec, PeopleScope, PeopleWindow,
    activity_page::{
        CursorState, PageBuildSpec, build_activity_page, decode_cursor, encode_cursor,
    },
    is_people_kind,
};
use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_core::Error;
use checklist_store_workspace_queries::SelectionAudience;
use checklist_wire_people::{ActivityData, ActivityRow, decode_workspace_activity};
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

fn sample_row(id: &str, reason: Option<&str>) -> ActivityRow {
    ActivityRow {
        id: id.to_owned(),
        project_id: "proj-a".to_owned(),
        kind: "ticket_updated".to_owned(),
        created_at: "2026-12-26T10:00:00Z".to_owned(),
        data: ActivityData {
            reason: reason.map(str::to_owned),
        },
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
fn activity_cursor_round_trips_and_rejects_malformed_or_invalid_offsets() {
    let state = CursorState {
        head: 500,
        basis: "visible".into(),
        offset: 50,
        prev: Some(0),
    };
    let bytes = encode_cursor(&state).unwrap();
    assert_eq!(decode_cursor(&bytes).unwrap(), state);

    for bad in [
        b"[]".as_slice(),
        b"[500,0,null]",
        br#"[500,0,null,""]"#,
        br#"[500,-1,null,"visible"]"#,
        br#"[500,10,10,"visible"]"#,
        br#"[500,10,-1,"visible"]"#,
        br#"[500,0,0,"visible"]"#,
        b"not-json",
    ] {
        assert!(matches!(decode_cursor(bad), Err(Error::CursorReset)));
    }
}

#[test]
fn activity_page_resumes_after_last_emitted_row_on_byte_limit() {
    let norm = json!([
        "workspace-activity-v1",
        "browser",
        null,
        "",
        5,
        1,
        1,
        ["proj-a"]
    ]);
    let rows = vec![
        sample_row("e1", Some(&"a".repeat(200))),
        sample_row("e2", Some(&"b".repeat(200))),
        sample_row("e3", Some(&"c".repeat(200))),
    ];
    let spec = PageBuildSpec {
        project: None,
        state: CursorState {
            head: 100,
            basis: "stable".into(),
            offset: 0,
            prev: None,
        },
        now: 1_766_760_000,
        limit: 5,
        total: 3,
        cap: 1100,
    };
    let page = build_activity_page(&spec, &norm, &TestCodec, rows.clone()).unwrap();
    assert!(page.rows.len() < 3 && !page.rows.is_empty());
    assert!(page.has_more);
    assert!(page.previous_cursor.is_none());
    let next_token = page.next_cursor.as_deref().unwrap();
    let next_state = decode_cursor(&TestCodec.open(&norm, spec.now, next_token).unwrap()).unwrap();
    assert_eq!(next_state.head, 100);
    assert_eq!(next_state.basis, spec.state.basis);
    assert_eq!(next_state.offset, page.rows.len() as i64);
    assert_eq!(next_state.prev, Some(0));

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
