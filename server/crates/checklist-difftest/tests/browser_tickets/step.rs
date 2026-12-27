use super::fixtures::{Fixture, PROJECT};
use super::helpers::{assert_parity, enroll_scope, get_browser, setup_seeded, start_env};
use super::net::Http;
use super::reader;
use serde_json::{Value, json};

#[tokio::test]
async fn step_record_covers_all_states_gates_claims_and_fixed_statement_budget() {
    let f = setup_seeded().await;
    sqlx::raw_sql(include_str!("step_seed.sql"))
        .execute(&f.pool)
        .await
        .unwrap();
    let no_needs_you = enroll_scope(
        &f,
        json!([{"project_id": PROJECT, "capabilities": ["projects_read", "tickets_read", "ticket_detail_read"]}]),
    )
    .await;
    let env = start_env(f).await;

    verify_four_draft_request_cases(&env.f, &env.http, &env.reader, &no_needs_you, &env.sel).await;
    verify_life_duplicate_waits_and_claims(&env.http, &env.f, &env.reader, &env.sel).await;
    verify_gates_earlier_manifest_and_complete(&env.http, &env.f, &env.reader, &env.sel).await;
    verify_detail_metadata_and_fixed_statements(&env.f, &env.http, &env.reader, &env.sel).await;
}

async fn verify_four_draft_request_cases(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    no_needs_you: &reader::Reader,
    sel: &str,
) {
    let path = format!("/v1/projects/{sel}/tickets/s-draft");
    let without_right = get_browser(http, no_needs_you, &path).await;
    let st0 = &without_right["data"]["item"]["step"];
    assert!(!st0["known"].as_array().unwrap().iter().any(|k| k == "owner_requests"));
    assert!(st0["owner_requests"].is_null());

    let zero_reqs = assert_parity(http, f, reader, &path).await;
    let st1 = &zero_reqs["data"]["item"]["step"];
    assert!(st1["known"].as_array().unwrap().iter().any(|k| k == "owner_requests"));
    assert_eq!(st1["owner_requests"], "0");
    assert_eq!(st1["readiness"], "draft");
    assert_eq!(st1["has_brief"], true);

    sqlx::raw_sql(
        "INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
            form_revision,blocking,state,created_at,updated_at,form)
         VALUES ('project-identity','req-draft-1',1,'s-draft','system','Checklist',1,true,'open',now(),now(),'{\"title\":\"Need input\"}');",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let one_req = assert_parity(http, f, reader, &path).await;
    let st2 = &one_req["data"]["item"]["step"];
    assert_eq!(st2["owner_requests"], "1");
    assert_eq!(st2["first_request_id"], "req-draft-1");
}

async fn verify_life_duplicate_waits_and_claims(
    http: &Http,
    f: &Fixture,
    reader: &reader::Reader,
    sel: &str,
) {
    let read_step = |id: &str| {
        let p = format!("/v1/projects/{sel}/tickets/{id}");
        async move { get_browser(http, reader, &p).await["data"]["item"]["step"].clone() }
    };
    let nobrief = read_step("s-nobrief").await;
    assert_eq!((&nobrief["readiness"], &nobrief["has_brief"]), (&json!("draft"), &json!(false)));
    assert_eq!(read_step("s-arch-done").await["closed_as"], "done");
    assert_eq!(read_step("s-arch-other").await["closed_as"], "other");
    let closed_other = read_step("s-closed-other").await;
    assert_eq!((&closed_other["life"], &closed_other["closed_as"]), (&json!("closed"), &json!("other")));
    assert_eq!(read_step("s-dup").await["canonical"]["id"], "ticket-one");

    let waits = read_step("s-waits").await;
    assert_eq!(waits["waits_count"], "1", "canceled prereq must NOT count as done");
    assert_eq!(waits["waits_for"]["id"], "s-canceled-prereq");
    assert_eq!(waits["can_pick_up"], false);

    let owner_claim = assert_parity(http, f, reader, &format!("/v1/projects/{sel}/tickets/s-owner-claim")).await;
    assert_eq!(owner_claim["data"]["item"]["step"]["holder"]["is_owner"], true);
    let other_ready = read_step("s-other-ready").await;
    assert!(other_ready["holder"].is_null());
    assert_eq!((&other_ready["can_pick_up"], &other_ready["owner_can_start"]), (&json!(true), &json!(false)));

    let owner_start = read_step("s-owner-start").await;
    assert_eq!((&owner_start["owner_can_start"], &owner_start["can_pick_up"]), (&json!(true), &json!(false)));
    let hold = read_step("s-hold").await;
    assert_eq!((&hold["release_hold"], &hold["can_complete"]), (&json!("R12"), &json!(false)));
    let unnamed = read_step("s-unnamed").await;
    assert!(unnamed["holder"]["name"].is_null() && unnamed["holder"]["quiet_after"].is_null());
}

async fn verify_gates_earlier_manifest_and_complete(
    http: &Http,
    f: &Fixture,
    reader: &reader::Reader,
    sel: &str,
) {
    let old_gate = get_browser(http, reader, &format!("/v1/projects/{sel}/tickets/s-old-gate")).await;
    let st_old = &old_gate["data"]["item"]["step"];
    assert_eq!(st_old["gates"]["passed"], "0", "earlier manifest pass must be ignored");
    assert_eq!(st_old["can_complete"], false);

    let comp = assert_parity(http, f, reader, &format!("/v1/projects/{sel}/tickets/s-complete")).await;
    let item = &comp["data"]["item"];
    assert_eq!(item["step"]["gates"]["required"], "1");
    assert_eq!(item["step"]["gates"]["passed"], "1");
    assert_eq!(item["step"]["can_complete"], true);
    assert_eq!(item["earlier_keys"], json!(["OLD-115"]));
    assert_eq!(item["pending_rules"], "3");
    assert_eq!(item["acceptance_revision"], "1");
    assert_eq!(
        item["requirements"]["checks"],
        json!(["Assess every applicable acceptance and project requirement on the exact target."])
    );
    assert!(item["requirements"]["reject_bar"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(item["requirements"]["policy_revision"], "1");
}

async fn verify_detail_metadata_and_fixed_statements(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    sel: &str,
) {
    let before_1 = f.checkouts();
    let _ = get_browser(http, reader, &format!("/v1/projects/{sel}/tickets?text=First&limit=1")).await;
    let c1 = f.checkouts() - before_1;
    let before_50 = f.checkouts();
    let _ = get_browser(http, reader, &format!("/v1/projects/{sel}/tickets?text=ID&limit=50")).await;
    let c50 = f.checkouts() - before_50;
    assert_eq!(c1, c50, "connection checkouts must stay constant between 1 row and 50 rows");
    let raw = include_str!("../../../../../apps/macos/Tests/Shared/next-step.json");
    let fixture: Value = serde_json::from_str(raw).unwrap();
    assert!(fixture["cases"].as_array().unwrap().len() >= 25);
}
