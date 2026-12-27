//! Security tests for `Note`, `NoteDeliveries`, `visible_note.sql` uniform-404 invariants,
//! nested record filtering, post-trash concealment, revocation, and `agents_read` name gating.

use crate::{
    fixtures::{Fixture, OTHER_PROJECT, PROJECT},
    helpers::{
        AGENT_LABEL_MARKER, PRIVATE_MARKER, enroll_caps, get_browser, get_browser_inm,
        get_json_browser, get_json_owner, publish_entity_event, read_sse_changes, start_seeded_env,
    },
    net::Http,
    reader::Reader,
};
use axum::http::{StatusCode, header};
use serde_json::{Value, json};

pub(crate) async fn run() {
    let env = start_seeded_env().await;
    let (f, http, full, sel) = (&env.f, &env.http, &env.full, &env.sel);

    let baseline_note_404 = fetch_404_body(
        http,
        full,
        &format!("/v1/projects/{sel}/messages/no-such-msg"),
        None,
    )
    .await;
    let baseline_del_404 = fetch_404_body(
        http,
        full,
        &format!("/v1/projects/{sel}/messages/no-such-msg/deliveries"),
        None,
    )
    .await;

    assert_hidden_notes_uniform_404(http, full, sel, &baseline_note_404, &baseline_del_404).await;
    assert_history_omits_hidden_notes(http, full, sel).await;
    assert_hidden_notes_emit_zero_sse_events(f, http).await;
    assert_visible_note_nested_checks(f, http, full, sel).await;
    assert_deliveries_filter_hidden_sessions(http, full, sel).await;
    assert_agents_read_gating(f, http, full, sel).await;
    assert_post_trash_concealment(f, http, full, sel, &baseline_note_404, &baseline_del_404).await;
    assert_revoked_grant_refused(f, http, sel).await;
}

async fn fetch_404_body(http: &Http, reader: &Reader, path: &str, inm: Option<&str>) -> Vec<u8> {
    let resp = match inm {
        Some(tag) => get_browser_inm(http, reader, path, tag).await,
        None => get_browser(http, reader, path).await,
    };
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "expected 404 {path} inm={inm:?}"
    );
    assert!(
        resp.headers().get(header::ETAG).is_none(),
        "no ETag on 404 {path}"
    );
    let body = resp.bytes().await.unwrap().to_vec();
    let text = String::from_utf8_lossy(&body);
    assert!(
        !text.contains(PRIVATE_MARKER),
        "404 leaked private marker on {path}"
    );
    body
}

async fn assert_hidden_notes_uniform_404(
    http: &Http,
    reader: &Reader,
    sel: &str,
    baseline_note: &[u8],
    baseline_del: &[u8],
) {
    let hidden_ids = [
        "private",
        "note-single-sess",
        "note-invalid",
        "note-trashed-ticket",
        "note-epic",
        "note-parentless",
        "note-foreign",
        "note-corr-private",
    ];
    for id in hidden_ids {
        let note_path = format!("/v1/projects/{sel}/messages/{id}");
        let del_path = format!("/v1/projects/{sel}/messages/{id}/deliveries");
        for inm in [None, Some("\"deadbeef\"")] {
            let nb = fetch_404_body(http, reader, &note_path, inm).await;
            assert_eq!(
                nb, baseline_note,
                "non-uniform Note 404 for {id} inm={inm:?}"
            );
            let db = fetch_404_body(http, reader, &del_path, inm).await;
            assert_eq!(
                db, baseline_del,
                "non-uniform Deliveries 404 for {id} inm={inm:?}"
            );
        }
    }
}

async fn assert_history_omits_hidden_notes(http: &Http, reader: &Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}/history?task_id=ticket-one&kind=message");
    let (body, _) = get_json_browser(http, reader, &path).await;
    let ids: Vec<&str> = body["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(ids.contains(&"owner-note"));
    for hidden in [
        "private",
        "note-single-sess",
        "note-invalid",
        "note-corr-private",
    ] {
        assert!(
            !ids.contains(&hidden),
            "History leaked hidden note {hidden}"
        );
    }
}

async fn assert_hidden_notes_emit_zero_sse_events(f: &Fixture, http: &Http) {
    let reader = enroll_caps(
        f,
        json!([
            "projects_read",
            "tickets_read",
            "ticket_detail_read",
            "events_read"
        ]),
    )
    .await;
    let boot_resp = get_browser(http, &reader, "/v1/workspace/bootstrap").await;
    assert_eq!(boot_resp.status(), StatusCode::OK);
    let boot: Value = serde_json::from_slice(&boot_resp.bytes().await.unwrap()).unwrap();
    let cursor = boot["event_cursor"].as_str().unwrap();

    for (project, kind, id) in [
        (PROJECT, "message", "private"),
        (PROJECT, "message", "note-single-sess"),
        (PROJECT, "message", "note-invalid"),
        (PROJECT, "message", "note-trashed-ticket"),
        (PROJECT, "message", "note-epic"),
        (PROJECT, "message", "note-parentless"),
        (PROJECT, "message", "note-corr-private"),
        (OTHER_PROJECT, "message", "note-foreign"),
        (PROJECT, "delivery", "del-on-private"),
        (PROJECT, "message", "owner-note"),
    ] {
        publish_entity_event(f, project, kind, id).await;
    }

    let frames = read_sse_changes(http, &reader, cursor).await;
    assert_eq!(
        frames.len(),
        1,
        "only the visible owner-note event may emit on /v1/events: {frames:?}"
    );
    assert_eq!(frames[0]["projection"], "history");
    let joined = json!(frames).to_string();
    assert!(!joined.contains(PRIVATE_MARKER));
    assert!(!joined.contains("del-on-private"));
}

async fn assert_visible_note_nested_checks(f: &Fixture, http: &Http, full: &Reader, sel: &str) {
    assert_owner_note_nested_records(http, full, sel).await;
    assert_note_request_gating_and_triage_parent(f, http, full, sel).await;
}

async fn assert_owner_note_nested_records(http: &Http, full: &Reader, sel: &str) {
    let (body, etag) = get_json_browser(
        http,
        full,
        &format!("/v1/projects/{sel}/messages/owner-note"),
    )
    .await;
    assert!(etag.is_none());
    let item = &body["data"]["item"];
    assert_eq!(item["parent"], "ticket");
    assert_eq!(item["parent_id"], "ticket-one");
    assert_eq!(item["content_verified"], true);
    assert_eq!(item["revision_state"], "corrected");
    let revs = item["revisions"].as_array().unwrap();
    assert_eq!(revs.len(), 1, "private correction must be omitted");
    assert_eq!(revs[0]["id"], "note-corr-public");

    let related = item["related"].as_array().unwrap();
    assert_eq!(related.len(), 1, "trashed related ticket must be omitted");
    assert_eq!(related[0]["id"], "ticket-two");

    let files = item["files"].as_array().unwrap();
    assert_eq!(
        files.len(),
        1,
        "unlinked file must be omitted from NoteDetail"
    );
    assert_eq!(files[0]["attachment_id"], "image");
    assert_eq!(item["request_id"], "ask");
}

async fn assert_note_request_gating_and_triage_parent(
    f: &Fixture,
    http: &Http,
    full: &Reader,
    sel: &str,
) {
    // Without `needs_you_read`, `request_id` is omitted.
    let no_ny = enroll_caps(
        f,
        json!(["projects_read", "tickets_read", "ticket_detail_read"]),
    )
    .await;
    let (no_ny_body, _) = get_json_browser(
        http,
        &no_ny,
        &format!("/v1/projects/{sel}/messages/owner-note"),
    )
    .await;
    assert!(no_ny_body["data"]["item"]["request_id"].is_null());

    // Owner-only backup request_id omitted for browser reader, shown for owner web.
    let backup_path = format!("/v1/projects/{sel}/messages/note-backup-req");
    let (b_backup, _) = get_json_browser(http, full, &backup_path).await;
    assert!(b_backup["data"]["item"]["request_id"].is_null());
    let o_backup = get_json_owner(http, f, &backup_path).await;
    assert_eq!(o_backup["data"]["item"]["request_id"], "ask-backup");

    // Triage note projects `parent = "triage"` with empty files.
    let (triage_body, _) = get_json_browser(
        http,
        full,
        &format!("/v1/projects/{sel}/messages/triage-note"),
    )
    .await;
    assert_eq!(triage_body["data"]["item"]["parent"], "triage");
    assert_eq!(triage_body["data"]["item"]["parent_id"], "triage");
    assert_eq!(triage_body["data"]["item"]["files"], json!([]));
}

async fn assert_deliveries_filter_hidden_sessions(http: &Http, full: &Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}/messages/owner-note/deliveries");
    let (body, etag) = get_json_browser(http, full, &path).await;
    assert!(etag.is_none());
    let rows = body["data"]["rows"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        3,
        "invalid and hidden-session deliveries must be omitted"
    );
    assert_delivery_one(&rows[0]);
    assert_delivery_two_and_fenced(&rows[1], &rows[2]);
}

fn assert_delivery_one(row: &Value) {
    assert_eq!(row["id"], "del-visible-1");
    assert_eq!(row["recipient"], AGENT_LABEL_MARKER);
    assert_eq!(row["state"], "acknowledged");
    assert_eq!(row["addressed_at"], "2026-12-26T17:01:00Z");
    let steps = row["steps"].as_array().unwrap();
    assert!(
        steps.iter().all(|s| !s["text"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("fenced")),
        "acknowledged delivery must not emit fenced step: {steps:?}"
    );
    assert!(steps.iter().any(|s| {
        s["text"]
            .as_str()
            .is_some_and(|t| t.contains("t3_thread_send"))
            && s["at"] == "2026-12-26T17:00:00Z"
            && s["actor"].is_null()
    }));
    assert!(steps.iter().any(|s| {
        s["text"]
            .as_str()
            .is_some_and(|t| t.contains("Marked addressed"))
            && s["at"] == "2026-12-26T17:01:00Z"
    }));
}

fn assert_delivery_two_and_fenced(queued: &Value, fenced: &Value) {
    assert_eq!(queued["id"], "del-visible-2");
    assert_eq!(queued["state"], "queued");
    let q_steps = queued["steps"].as_array().unwrap();
    assert!(
        q_steps.iter().all(|s| !s["text"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("fenced")),
        "queued delivery must not emit fenced step: {q_steps:?}"
    );
    assert!(q_steps.iter().any(|s| {
        s["text"]
            .as_str()
            .is_some_and(|t| t.contains("codex_app_queue"))
            && s["at"] == "2026-12-26T17:02:00Z"
            && s["actor"].is_null()
    }));

    assert_eq!(fenced["id"], "del-fenced");
    assert_eq!(fenced["state"], "fenced");
    let f_steps = fenced["steps"].as_array().unwrap();
    assert!(f_steps.iter().any(|s| {
        s["text"]
            .as_str()
            .is_some_and(|t| t.contains("Delivery fenced"))
            && s["at"] == "2026-12-26T17:03:00Z"
            && s["actor"].is_null()
    }));
}

async fn assert_agents_read_gating(f: &Fixture, http: &Http, full: &Reader, sel: &str) {
    let no_agents = enroll_caps(
        f,
        json!([
            "projects_read",
            "tickets_read",
            "ticket_detail_read",
            "needs_you_read"
        ]),
    )
    .await;
    let check_paths = [
        format!("/v1/projects/{sel}/triages/triage/stays"),
        format!("/v1/projects/{sel}/batches/batch-1"),
        format!("/v1/projects/{sel}/tickets/ticket-one/requests"),
        format!("/v1/projects/{sel}/tickets/ticket-one/health"),
        format!("/v1/projects/{sel}/tickets/ticket-one/submissions"),
        format!("/v1/projects/{sel}/tickets/ticket-one/submissions/manifest"),
        format!("/v1/projects/{sel}/messages/owner-note/deliveries"),
    ];
    for path in &check_paths {
        let (restricted, _) = get_json_browser(http, &no_agents, path).await;
        assert!(
            !restricted.to_string().contains(AGENT_LABEL_MARKER),
            "without agents_read, {path} leaked agent label: {restricted}"
        );
        let (privileged, _) = get_json_browser(http, full, path).await;
        assert!(
            privileged.to_string().contains(AGENT_LABEL_MARKER),
            "with agents_read, expected agent label in {path}: {privileged}"
        );
    }
    let (del_no_agents, _) = get_json_browser(http, &no_agents, &check_paths[6]).await;
    assert!(del_no_agents["data"]["rows"][0]["recipient"].is_null());
    assert_null_step_actors(&del_no_agents["data"]["rows"][0]["steps"]);
}

fn assert_null_step_actors(steps: &Value) {
    for step in steps.as_array().into_iter().flatten() {
        assert!(
            step["actor"].is_null(),
            "delivery step actor leaked without agents_read"
        );
    }
}

async fn assert_post_trash_concealment(
    f: &Fixture,
    http: &Http,
    reader: &Reader,
    sel: &str,
    baseline_note: &[u8],
    baseline_del: &[u8],
) {
    // Reader saw `owner-note` above; now move `ticket-one` to Trash and re-read by ID.
    sqlx::query(
        "UPDATE checklist.tickets SET trashed=true WHERE project_id=$1 AND id='ticket-one'",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    let note_path = format!("/v1/projects/{sel}/messages/owner-note");
    let del_path = format!("/v1/projects/{sel}/messages/owner-note/deliveries");
    for inm in [None, Some("\"deadbeef\"")] {
        assert_eq!(
            fetch_404_body(http, reader, &note_path, inm).await,
            baseline_note
        );
        assert_eq!(
            fetch_404_body(http, reader, &del_path, inm).await,
            baseline_del
        );
    }
}

async fn assert_revoked_grant_refused(f: &Fixture, http: &Http, sel: &str) {
    let reader = enroll_caps(
        f,
        json!(["projects_read", "tickets_read", "ticket_detail_read"]),
    )
    .await;
    f.service
        .revoke_browser_reader(&f.operator, reader.revoke(None))
        .await
        .unwrap();
    let resp = get_browser_inm(
        http,
        &reader,
        &format!("/v1/projects/{sel}/messages/triage-note"),
        "\"deadbeef\"",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
