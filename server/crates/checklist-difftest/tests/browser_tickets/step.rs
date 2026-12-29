use super::fixtures::{Fixture, PROJECT};
use super::helpers::{TestEnv, assert_parity, enroll_scope, get_browser, setup_seeded, start_env};
use super::net::Http;
use super::{reader, seed};
use checklist_domain::{browser_selector, identity::BrowserCapability};
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserBody, BrowserReadSpec, BrowserRequest,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};
use pg_counter::Measured;
use reqwest::Method;
use serde_json::{Value, json};

#[path = "../browser_ticket_records/pg_counter.rs"]
mod pg_counter;

#[tokio::test]
async fn step_record_covers_all_states_gates_and_claims() {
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
    verify_life_and_prerequisites(&env).await;
    verify_claims(&env).await;
    verify_gates_earlier_manifest_and_complete(&env.http, &env.f, &env.reader, &env.sel).await;
    verify_frozen_empty_gates(&env.http, &env.f, &env.reader, &env.sel).await;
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
    assert!(
        !st0["known"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k == "owner_requests")
    );
    assert!(st0["owner_requests"].is_null());

    let zero_reqs = assert_parity(http, f, reader, &path).await;
    let st1 = &zero_reqs["data"]["item"]["step"];
    assert!(
        st1["known"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k == "owner_requests")
    );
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

async fn read_step(env: &TestEnv, id: &str) -> Value {
    let path = format!("/v1/projects/{}/tickets/{id}", env.sel);
    get_browser(&env.http, &env.reader, &path).await["data"]["item"]["step"].clone()
}

/// This test alone writes a status of the category `closed`. No command can, and the page refuses such a ticket.
async fn read_impossible_step(env: &TestEnv, id: &str) -> Value {
    let path = format!("/v1/projects/{}/tickets/{id}", env.sel);
    let request = env
        .http
        .browser_request(&env.http.gateway, Method::GET, &path, &env.reader);
    super::net::body(request).await["data"]["item"]["step"].clone()
}

async fn verify_life_and_prerequisites(env: &TestEnv) {
    let nobrief = read_step(env, "s-nobrief").await;
    assert_eq!(
        (&nobrief["readiness"], &nobrief["has_brief"]),
        (&json!("draft"), &json!(false))
    );
    assert_eq!(read_step(env, "s-arch-done").await["closed_as"], "done");
    let archived_other = read_impossible_step(env, "s-arch-other").await;
    assert_eq!(archived_other["closed_as"], "other");
    let closed_other = read_impossible_step(env, "s-closed-other").await;
    assert_eq!(
        (&closed_other["life"], &closed_other["closed_as"]),
        (&json!("closed"), &json!("other"))
    );
    assert_eq!(
        read_step(env, "s-dup").await["canonical"]["id"],
        "ticket-one"
    );

    let waits = read_step(env, "s-waits").await;
    assert_eq!(
        waits["waits_count"], "1",
        "canceled prereq must NOT count as done"
    );
    assert_eq!(waits["waits_for"]["id"], "s-canceled-prereq");
    assert_eq!(waits["can_pick_up"], false);
}

async fn verify_claims(env: &TestEnv) {
    let owner_claim = assert_parity(
        &env.http,
        &env.f,
        &env.reader,
        &format!("/v1/projects/{}/tickets/s-owner-claim", env.sel),
    )
    .await;
    assert_eq!(
        owner_claim["data"]["item"]["step"]["holder"]["is_owner"],
        true
    );
    let other_ready = read_step(env, "s-other-ready").await;
    assert!(other_ready["holder"].is_null());
    assert_eq!(
        (&other_ready["can_pick_up"], &other_ready["owner_can_start"]),
        (&json!(true), &json!(false))
    );

    let owner_start = read_step(env, "s-owner-start").await;
    assert_eq!(
        (&owner_start["owner_can_start"], &owner_start["can_pick_up"]),
        (&json!(true), &json!(false))
    );
    let hold = read_step(env, "s-hold").await;
    assert_eq!(
        (&hold["release_hold"], &hold["can_complete"]),
        (&json!("R12"), &json!(false))
    );
    let unnamed = read_step(env, "s-unnamed").await;
    assert!(unnamed["holder"]["name"].is_null() && unnamed["holder"]["quiet_after"].is_null());
}

async fn verify_gates_earlier_manifest_and_complete(
    http: &Http,
    f: &Fixture,
    reader: &reader::Reader,
    sel: &str,
) {
    let old_gate = get_browser(
        http,
        reader,
        &format!("/v1/projects/{sel}/tickets/s-old-gate"),
    )
    .await;
    let st_old = &old_gate["data"]["item"]["step"];
    assert_eq!(st_old["gates"]["required"], "1", "missing gates use policy");
    assert_eq!(
        st_old["gates"]["passed"], "0",
        "earlier manifest pass must be ignored"
    );
    assert_eq!(st_old["can_complete"], false);

    let comp = assert_parity(
        http,
        f,
        reader,
        &format!("/v1/projects/{sel}/tickets/s-complete"),
    )
    .await;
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
    assert!(
        item["requirements"]["reject_bar"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(item["requirements"]["policy_revision"], "1");
}

async fn verify_frozen_empty_gates(http: &Http, f: &Fixture, reader: &reader::Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}/tickets/s-old-gate");
    // The current policy requires review, but this submission froze an empty gate list.
    sqlx::raw_sql(
        r#"INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
           VALUES ('project-identity','m-zero',1,'s-old-gate',decode(repeat('3d',32),'hex'),2,now(),'{"required_gates":[]}');
           UPDATE checklist.tickets SET current_manifest_id='m-zero'
           WHERE project_id='project-identity' AND id='s-old-gate';"#,
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let current = assert_parity(http, f, reader, &path).await;
    let step = &current["data"]["item"]["step"];
    assert_eq!(
        step["gates"],
        json!({"required":"0","open":"0","passed":"0","failed":"0"})
    );
    assert_eq!(step["can_complete"], true);

    sqlx::query(
        r#"UPDATE checklist.tickets SET details='{"acceptance_revision":3}'
           WHERE project_id='project-identity' AND id='s-old-gate'"#,
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let stale = assert_parity(http, f, reader, &path).await;
    let step = &stale["data"]["item"]["step"];
    assert_eq!(step["gates"]["required"], "1");
    assert_eq!(step["can_complete"], false);
}

#[test]
fn shared_next_step_fixture_is_populated() {
    let raw = include_str!("../../../../../apps/macos/Tests/Shared/next-step.json");
    let fixture: Value = serde_json::from_str(raw).unwrap();
    assert!(fixture["cases"].as_array().unwrap().len() >= 25);
}

#[tokio::test]
async fn ticket_list_and_detail_have_fixed_statement_counts() {
    let m = Measured::new().await;
    seed::seed_tickets(&m.f).await;
    sqlx::raw_sql(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         SELECT 'project-identity','dep-'||i,'ID-'||(100+i),1,'epic','ready','Budget '||i,'ready'
         FROM generate_series(1,50) i;
         INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
         SELECT 'project-identity',src||i,1,src,'dep-'||i,'depends_on',true,'active'
         FROM (VALUES ('ticket-one',1),('ticket-two',50)) limits(src,n), generate_series(1,n) i;",
    )
    .execute(&m.f.pool)
    .await
    .unwrap();
    let browser = reader::enroll_all(&m.f).await;
    // Whole-read budgets include authentication, the snapshot and the page or detail.
    for (route, viewer, list_max, detail_max) in [
        ("browser", Some(&browser), 16, 14),
        ("owner web", None, 15, 13),
    ] {
        let one = measure_tickets(&m, viewer, 1, "ticket-one").await;
        let many = measure_tickets(&m, viewer, 50, "ticket-two").await;
        eprintln!("{route} SQL statements (list, detail) for 1 and 50: {one:?}, {many:?}");
        assert!((1..=list_max).contains(&one.0), "{route} list: {one:?}");
        assert!((1..=detail_max).contains(&one.1), "{route} detail: {one:?}");
        assert_eq!(
            one, many,
            "list and detail SQL counts must be independent of row count"
        );
    }
}

async fn measure_tickets(
    m: &Measured,
    viewer: Option<&reader::Reader>,
    count: usize,
    ticket: &str,
) -> (usize, usize) {
    let query = format!("text=Budget&limit={count}");
    let (page, list_count) = measured_read(m, viewer, None, Some(&query)).await;
    let units = page["data"]["tickets_page"]["units"].as_array().unwrap();
    assert_eq!(units.len(), count);
    assert!(units.iter().all(|unit| unit["kind"] == "ticket"));
    let (detail, detail_count) = measured_read(m, viewer, Some(ticket), None).await;
    assert_eq!(
        detail["data"]["item"]["step"]["waits_count"],
        count.to_string()
    );
    (list_count, detail_count)
}

async fn measured_read(
    m: &Measured,
    viewer: Option<&reader::Reader>,
    object: Option<&str>,
    raw_query: Option<&str>,
) -> (Value, usize) {
    let (kind, capability) = match object {
        Some(_) => (ReadKind::Ticket, BrowserCapability::TicketDetailRead),
        None => (ReadKind::Tickets, BrowserCapability::TicketsRead),
    };
    let project = browser_selector::encode(PROJECT).unwrap();
    let query = ReadQuery::parse(kind, raw_query).unwrap();
    let spec = BrowserReadSpec {
        path: ReadPath {
            kind,
            project: Some(&project),
            object,
            item: None,
        },
        query: &query,
        capability,
        validator: None,
        draft_readiness: |_, _, _, _| Box::pin(async { Ok(true) }),
    };
    let key = CursorKey::new(1, [77; 32]);
    let access = m.f.service.project_access();
    m.reset();
    let response = match viewer {
        Some(reader) => {
            let request = BrowserRequest {
                access: reader.credentials.access_token.clone(),
                login: reader::LOGIN.to_owned(),
                origin: reader::ORIGIN.to_owned(),
                session: reader.session.clone(),
            };
            access.browser_rich(request, &key, spec).await
        }
        None => {
            access
                .owner_web_rich(&m.f.owner.access_token, &key, spec)
                .await
        }
    }
    .unwrap();
    let BrowserBody::Json(body) = response.body else {
        panic!("expected JSON ticket response")
    };
    (body, m.statements())
}
