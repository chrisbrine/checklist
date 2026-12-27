use super::*;
use crate::browser_selector;
use serde_json::json;

fn selector() -> String {
    browser_selector::encode("proj-demo").unwrap()
}

fn b64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut chunks = bytes.chunks_exact(3);
    for chunk in chunks.by_ref() {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        for shift in [18, 12, 6, 0] {
            out.push(TABLE[((n >> shift) & 63) as usize] as char);
        }
    }
    match chunks.remainder() {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            for shift in [18, 12, 6] {
                out.push(TABLE[((n >> shift) & 63) as usize] as char);
            }
        }
        _ => (),
    }
    out
}

#[test]
fn recognizes_all_eleven_new_ticket_and_group_routes() {
    let p = selector();
    let cases = [
        ("triages/g1/stays", ReadKind::TriageStays, Some("g1"), None),
        ("triages/g1/batches", ReadKind::TriageBatches, Some("g1"), None),
        ("batches/b1", ReadKind::BatchDetail, Some("b1"), None),
        ("tickets/t1/requests", ReadKind::TicketRequests, Some("t1"), None),
        ("tickets/t1/health", ReadKind::TicketHealth, Some("t1"), None),
        ("tickets/t1/earlier-files", ReadKind::EarlierFiles, Some("t1"), None),
        ("tickets/t1/sources", ReadKind::TicketSources, Some("t1"), None),
        ("tickets/t1/submissions", ReadKind::Submissions, Some("t1"), None),
        ("tickets/t1/submissions/m1", ReadKind::SubmissionDetail, Some("t1"), Some("m1")),
        ("messages/msg1", ReadKind::Note, Some("msg1"), None),
        ("messages/msg1/deliveries", ReadKind::NoteDeliveries, Some("msg1"), None),
    ];
    for (tail, kind, object, item) in cases {
        let path = format!("/v1/projects/{p}/{tail}");
        let parsed = ReadPath::recognize(&path).expect(&path);
        assert_eq!(
            (parsed.kind, parsed.project, parsed.object, parsed.item),
            (kind, Some(p.as_str()), object, item)
        );
    }
}

#[test]
fn rejects_invalid_ticket_and_group_paths() {
    let p = selector();
    for tail in [
        "triages/g1",
        "triages/g1/unknown",
        "batches",
        "batches/b1/members",
        "messages",
        "messages/msg1/unknown",
        "tickets/t1/submissions/m1/extra",
    ] {
        let bad = format!("/v1/projects/{p}/{tail}");
        assert!(ReadPath::recognize(&bad).is_none(), "{bad}");
    }
}

#[test]
fn enforces_paged_and_cacheable_for_new_kinds() {
    let empty = ReadQuery::default();
    let table = [
        (ReadKind::TriageStays, true, true, SMALL_PAGE_BYTES),
        (ReadKind::TriageBatches, true, true, SMALL_PAGE_BYTES),
        (ReadKind::BatchDetail, false, true, PAGE_BYTES),
        (ReadKind::TicketRequests, true, true, SMALL_PAGE_BYTES),
        (ReadKind::TicketHealth, false, true, PAGE_BYTES),
        (ReadKind::EarlierFiles, true, true, SMALL_PAGE_BYTES),
        (ReadKind::TicketSources, true, false, SMALL_PAGE_BYTES),
        (ReadKind::Submissions, true, true, PAGE_BYTES),
        (ReadKind::SubmissionDetail, false, true, PAGE_BYTES),
        (ReadKind::Note, false, false, PAGE_BYTES),
        (ReadKind::NoteDeliveries, true, false, SMALL_PAGE_BYTES),
    ];
    for (kind, paged, cacheable, limit) in table {
        assert_eq!(
            (
                kind.paged(),
                kind.cacheable(&empty),
                kind.byte_limit(&empty)
            ),
            (paged, cacheable, limit),
            "{kind:?}"
        );
    }
}

#[test]
fn validates_changed_query_parameters() {
    let trash_view = json!({"view": {"surface": "trash", "status_filter": "all", "tag_filter": "all", "group_by": "status", "order_by": "manual"}});
    let trash_q = format!("filter={}", b64url(trash_view.to_string().as_bytes()));
    let cases = [
        (ReadKind::Tickets, Some(trash_q.as_str()), true),
        (ReadKind::Projects, Some("state=archived"), true),
        (ReadKind::Projects, Some("state=active"), false),
        (ReadKind::Project, Some("more=1"), true),
        (ReadKind::Project, Some("more=2"), false),
        (ReadKind::Attachments, Some("more=1&limit=25"), true),
        (ReadKind::Attachments, Some("more=0"), false),
        (ReadKind::Triages, Some("state=past&text=release"), true),
        (ReadKind::Triages, Some("state=bogus"), false),
        (
            ReadKind::Epics,
            Some("epic_id=e1&text=ui&archived=true"),
            true,
        ),
        (ReadKind::Epics, Some("archived=yes"), false),
    ];
    for (kind, q, ok) in cases {
        assert_eq!(ReadQuery::parse(kind, q).is_ok(), ok, "{kind:?} {q:?}");
    }
}

#[test]
fn validates_history_and_new_read_query_parameters() {
    let cases = [
        (ReadKind::History, Some("task_id=t1&kind=message"), true),
        (ReadKind::History, Some("triage_id=g1&kind=event"), true),
        (ReadKind::History, None, false),
        (ReadKind::History, Some("task_id=t1&triage_id=g1"), false),
        (ReadKind::History, Some("task_id=t1&kind=other"), false),
        (
            ReadKind::TriageStays,
            Some("state=current&limit=50&cursor=abc"),
            true,
        ),
        (ReadKind::TriageStays, Some("state=all"), false),
        (ReadKind::BatchDetail, Some("limit=10"), false),
        (ReadKind::TicketHealth, Some("limit=10"), false),
        (ReadKind::Note, Some("cursor=abc"), false),
    ];
    for (kind, q, ok) in cases {
        assert_eq!(ReadQuery::parse(kind, q).is_ok(), ok, "{kind:?} {q:?}");
    }
    let batch = ReadQuery::parse(ReadKind::BatchDetail, Some("members=cursor_1")).unwrap();
    assert!(!batch.without_cursor().has("members"));
}

#[test]
fn legacy_project_and_attachment_wire_bytes_do_not_grow() {
    let project = json!({
        "id":"p","selector":"p1_70","name":"Demo","revision":"1","archived":false,
        "brief":"","pinned_decisions":[],"icon":null
    });
    let typed: dto::Project = serde_json::from_value(project.clone()).unwrap();
    assert_eq!(
        serde_json::to_vec(&json!(typed)).unwrap(),
        serde_json::to_vec(&project).unwrap()
    );

    let att = json!({
        "id":"a","project_id":"p","task_id":"t","version":"1","sha256":null,
        "media_type":"text/plain","display_name":"notes.txt","preview_available":false,
        "availability":"available"
    });
    let typed: dto::Attachment = serde_json::from_value(att.clone()).unwrap();
    assert_eq!(
        serde_json::to_vec(&json!(typed)).unwrap(),
        serde_json::to_vec(&att).unwrap()
    );
}
