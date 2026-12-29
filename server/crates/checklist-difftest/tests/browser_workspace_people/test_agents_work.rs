//! Integration checks for Agents `view=work` roster and sessions reads (CL-905).

use crate::{
    fixtures::{Fixture, OTHER_PROJECT, PROJECT},
    helpers::{
        ARCHIVED_PROJECT, assert_status_code, browser_json, enroll_agent_pair, enroll_projects,
        find_row, get_browser, get_browser_inm, owner_json, selector, start_people_fixture,
    },
    net::Http,
    seed_people::{MACHINE_REPORTED, MACHINE_REVOKED, MACHINE_VERIFIED},
    shared_pages,
};
use axum::http::StatusCode;
use serde_json::{Value, json};

#[tokio::test]
async fn agents_work_view_parity_boundaries_unknown_computer_and_ticket_gate() {
    let (f, http, _running) = start_people_fixture().await;
    let (full, agents_only) = enroll_agent_pair(&f, 51).await;

    check_parity_and_boundaries(&f, &http, &full).await;
    check_quiet_and_ended_separation(&f, &http, &full).await;
    check_unknown_computer_expansion(&f, &http, &full).await;
    check_agents_without_tickets_read(&http, &agents_only).await;
    check_non_cacheable_and_refusals(&f, &http, &full).await;
    let (owner, sel) = (&f.owner.access_token, selector(PROJECT));
    shared_pages::read_examples("browser_workspace_people", &http, owner, &sel).await;
}

async fn check_parity_and_boundaries(f: &Fixture, http: &Http, full: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let path = format!("/v1/agents/roster?project_id={sel}&view=work");
    let (browser, etag_b) = browser_json(http, full, &path).await;
    let (owner, etag_o) = owner_json(http, f, &path).await;
    assert!(
        etag_b.is_none() && etag_o.is_none(),
        "view=work must omit ETag"
    );
    assert_eq!(
        browser["data"], owner["data"],
        "equal-scope browser/owner parity"
    );

    let rows = browser["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2]["id"], "unknown");
    assert_ne!(rows[0]["id"], rows[1]["id"]);
    for issuer in [MACHINE_VERIFIED, MACHINE_REPORTED, MACHINE_REVOKED] {
        assert!(!browser.to_string().contains(issuer));
    }

    let verified = &rows[1];
    assert_eq!(verified["label"], "Verified Mac");
    assert_eq!(verified["name_source"], "verified");
    assert_eq!(verified["session_count"], "2");
    assert_verified_sessions(verified);
    assert_reported_computer(rows);

    // All-projects owner aggregate excludes archived projects
    let (owner_all, _) =
        owner_json(http, f, "/v1/agents/roster?view=work&include_quiet=true").await;
    assert!(!owner_all["data"].to_string().contains(ARCHIVED_PROJECT));
}

fn assert_reported_computer(rows: &[Value]) {
    let reported = &rows[0];
    assert_eq!(reported["label"], "Nalgrove Worker");
    assert_eq!(reported["name_source"], "reported");
    assert_eq!(reported["platform"], "linux");
    assert_eq!(reported["sessions"][0]["environment"], "container");
}

fn assert_verified_sessions(verified: &Value) {
    let v_sessions = verified["sessions"].as_array().unwrap();
    let worker = find_row(v_sessions, "sess-working");
    assert_eq!(worker["activity"], "active");
    assert_eq!(worker["observation"], "observed");
    assert_eq!(worker["environment"], "host");
    assert_eq!(worker["stated_role"]["role"], "reviewer");
    assert!(worker["stated_role"].get("session_revision").is_none());

    let work = worker["work"].as_array().unwrap();
    let work_ids: Vec<&str> = work.iter().map(|w| w["id"].as_str().unwrap()).collect();
    assert_eq!(work_ids, vec!["task-rev", "task-impl"]);

    let orch = find_row(v_sessions, "sess-orch");
    assert_eq!(orch["activity"], "active");
    assert_eq!(orch["work"][0]["kind"], "triage");
    assert_eq!(orch["work"][0]["key"], "ID-T1");
    assert_eq!(orch["work"][0]["role"], "orchestrator");
}

async fn check_quiet_and_ended_separation(f: &Fixture, http: &Http, full: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let quiet_path = format!("/v1/agents/roster?project_id={sel}&view=work&include_quiet=true");
    let (browser, _) = browser_json(http, full, &quiet_path).await;
    let (owner, _) = owner_json(http, f, &quiet_path).await;
    assert_eq!(browser["data"], owner["data"]);

    let verified = &browser["data"]["rows"][1];
    let computer = verified["id"].as_str().unwrap();
    assert_eq!(verified["session_count"], "3");
    let sessions = verified["sessions"].as_array().unwrap();
    let quiet = find_row(sessions, "sess-quiet");
    assert_eq!(quiet["activity"], "quiet");
    assert_eq!(quiet["lifecycle"], "current");

    for excluded in ["sess-ended", "sess-closed", "sess-revoked", "sess-fenced"] {
        assert!(
            sessions.iter().all(|s| s["id"] != excluded),
            "{excluded} must stay out of work roster even with include_quiet=true"
        );
    }

    // Ended history appears only with include_ended=true on /v1/agents
    let ended_path =
        format!("/v1/agents?project_id={sel}&machine_id={computer}&view=work&include_ended=true");
    let (ended, _) = browser_json(http, full, &ended_path).await;
    let rows = ended["data"]["rows"].as_array().unwrap();
    assert_eq!(find_row(rows, "sess-ended")["lifecycle"], "ended");
    assert_eq!(find_row(rows, "sess-closed")["lifecycle"], "closed");
    assert_eq!(find_row(rows, "sess-revoked")["lifecycle"], "revoked");
    assert!(find_row(rows, "sess-revoked").get("activity").is_none());
    assert!(find_row(rows, "sess-revoked").get("work").is_none());
}

async fn check_unknown_computer_expansion(f: &Fixture, http: &Http, full: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let path = format!("/v1/agents/roster?project_id={sel}&view=work&include_quiet=true");
    let (roster, _) = browser_json(http, full, &path).await;
    let unknown = find_row(roster["data"]["rows"].as_array().unwrap(), "unknown");
    assert_eq!(unknown["label"], "Unknown computer");
    assert_eq!(unknown["name_source"], "unknown");
    let nested = unknown["sessions"].as_array().unwrap();
    let unlinked = find_row(nested, "sess-unlinked");
    assert_eq!(unlinked["machine_id"], Value::Null);
    assert_eq!(unlinked["observation"], "unknown");
    assert!(unlinked.get("last_contact").is_none());
    assert_eq!(unlinked["activity"], "active");
    let orphaned = find_row(nested, "sess-rev-host");
    assert_eq!(orphaned["machine_id"], Value::Null);
    assert_eq!(orphaned["activity"], "quiet");

    let expand = format!("/v1/agents?project_id={sel}&machine_id=unknown&view=work");
    let (browser, _) = browser_json(http, full, &expand).await;
    let (owner, _) = owner_json(http, f, &expand).await;
    assert_eq!(browser["data"], owner["data"]);
    let rows = browser["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|s| s["machine_id"].is_null()));
}

async fn check_agents_without_tickets_read(http: &Http, agents_only: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let active_only = format!("/v1/agents/roster?project_id={sel}&view=work");
    let (roster, _) = browser_json(http, agents_only, &active_only).await;
    let rows = roster["data"]["rows"].as_array().unwrap();
    // sess-working (180m old) and sess-orch (240m old) MUST NOT appear active without TicketsRead
    assert!(rows.iter().all(|c| c["label"] != "Verified Mac"));
    assert!(rows.iter().all(|c| c["id"] != "unknown"));

    let with_quiet = format!("/v1/agents/roster?project_id={sel}&view=work&include_quiet=true");
    let (quiet_roster, _) = browser_json(http, agents_only, &with_quiet).await;
    let verified = &quiet_roster["data"]["rows"][1];
    let worker = find_row(verified["sessions"].as_array().unwrap(), "sess-working");
    assert_eq!(worker["activity"], "quiet");
    assert!(
        worker.get("work").is_none(),
        "work must be omitted without TicketsRead"
    );
}

async fn check_non_cacheable_and_refusals(f: &Fixture, http: &Http, full: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let other_sel = selector(OTHER_PROJECT);
    let work_path = format!("/v1/agents/roster?project_id={sel}&view=work");
    let inm = get_browser_inm(http, full, &work_path, "\"deadbeef\"").await;
    assert_eq!(inm.status(), StatusCode::OK, "view=work must never 304");

    // Default roster without view=work remains unchanged & cacheable
    let legacy = format!("/v1/agents/roster?project_id={sel}");
    let (_, legacy_etag) = browser_json(http, full, &legacy).await;
    assert!(legacy_etag.is_some());

    // Forbidden explicit project rejected
    let other = format!("/v1/agents/roster?project_id={other_sel}&view=work");
    assert_eq!(
        get_browser(http, full, &other).await.status(),
        StatusCode::FORBIDDEN
    );

    // Reader without AgentsRead refused
    let no_agents = enroll_projects(
        f,
        json!([{"project_id": PROJECT, "capabilities": ["projects_read", "tickets_read"]}]),
        53,
    )
    .await;
    assert_status_code(
        get_browser(http, &no_agents, &work_path).await,
        StatusCode::FORBIDDEN,
        None,
        "missing agents_read",
    )
    .await;
}
