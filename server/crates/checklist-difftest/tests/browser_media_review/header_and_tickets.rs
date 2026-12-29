use super::fixtures::{Fixture, PROJECT};
use super::net::{Http, body};
use super::reader::{self, Reader};
use super::seed;
use axum::http::{StatusCode, header};
use checklist_domain::{browser_selector, identity::BrowserCapability};
use checklist_store_media_authoring as media;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) async fn run_header_and_tickets() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::ensure_ticket_scaffolding(&f.pool, PROJECT).await;
    seed_51_fixture(&f).await;

    let full = reader::enroll_all(&f).await;
    let no_tickets = reader_without_tickets(&f).await;
    let (http, _run) = Http::start(&f).await;
    let sel = browser_selector::encode(PROJECT).unwrap();

    let (dir_cur, tkt_cur) = check_51_pages(&http, &full, &sel).await;
    check_swapped_cursors(&http, &full, &sel, &dir_cur, &tkt_cur).await;
    check_no_tickets_capability(&http, &no_tickets, &sel).await;
    check_trashed_receipt_destinations_and_etag(&f, &http, &full, &sel).await;
    check_closed_round_unsent_and_relinked_item(&f, &http, &full, &sel).await;
}

async fn reader_without_tickets(f: &Fixture) -> Reader {
    let reader = reader::enroll_all(f).await;
    let mut scope = reader.set_scope(1);
    scope.projects[0].capabilities = vec![
        BrowserCapability::ProjectsRead,
        BrowserCapability::MediaRead,
        BrowserCapability::NeedsYouRead,
        BrowserCapability::EventsRead,
    ];
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    reader
}

async fn seed_51_fixture(f: &Fixture) {
    let mut db = f.pool.begin().await.unwrap();
    let (_, def) = seed::seed_type_and_def(
        &mut db,
        PROJECT,
        "type-hdr",
        "def-hdr",
        "Header Type",
        seed::default_schema("type-hdr"),
    )
    .await;
    let ctx = seed_51_directions(&mut db).await;
    db.commit().await.unwrap();

    for i in 0..52 {
        seed::insert_ticket(
            &f.pool,
            PROJECT,
            &format!("tkt-{i:03}"),
            &format!("MD-{}", i + 1),
            &format!("Ticket {i}"),
        )
        .await;
    }

    let mut db = f.pool.begin().await.unwrap();
    seed_51_items_and_round(&mut db, &def, &ctx).await;
    db.commit().await.unwrap();
}

async fn seed_51_directions(db: &mut PgConnection) -> media::Record {
    let mut dir_ids = Vec::new();
    for i in 0..51 {
        let did = format!("dir-{i:03}");
        let rec = seed::rec(
            media::CONTEXT,
            &did,
            json!({
                "type_id": "type-hdr", "round_id": "round-51", "kind": "instruction",
                "instruction_kind": if i == 0 { "rubric" } else { "direction" },
                "body": format!("Direction #{i}")
            }),
        );
        seed::insert(db, &rec).await;
        dir_ids.push(did);
    }
    let ctx = seed::rec(
        media::CONTEXT,
        "ctx-51",
        json!({"round_id": "round-51", "type_revision_id": "def-hdr", "kind": "snapshot", "source_ids": dir_ids}),
    );
    seed::insert(db, &ctx).await;
    ctx
}

async fn seed_51_items_and_round(db: &mut PgConnection, def: &media::Record, ctx: &media::Record) {
    let mut sends = Vec::new();
    let mut pairs = Vec::new();
    for i in 0..51 {
        let (item_id, target_id, dec_id, tkt_id) = (
            format!("item-{i:03}"),
            format!("tgt-{i:03}"),
            format!("dec-{i:03}"),
            format!("tkt-{i:03}"),
        );
        let (basis, b64) = seed::basis_pair(&format!("hdr-basis-{i}"));
        let item = seed::rec(
            media::ITEM,
            &item_id,
            json!({"round_id": "round-51", "state": "published", "title": format!("Item {i}"), "order": i, "task_id": tkt_id, "last_decision_id": dec_id}),
        );
        let target = seed::rec(
            media::TARGET,
            &target_id,
            json!({"round_id": "round-51", "item_id": item_id, "title": format!("Item {i}"), "type_revision_id": "def-hdr", "context_id": "ctx-51", "publication_ready": true, "review_basis_signature": basis, "review_basis_base64": b64, "candidate_ids": [], "metadata": {}}),
        );
        let dec = seed::rec(
            "media_owner_decision",
            &dec_id,
            json!({"round_id": "round-51", "item_id": item_id, "target_id": target_id, "disposition": "accepted", "note": "", "review_basis_signature": basis}),
        );
        seed::insert(db, &item).await;
        seed::insert(db, &target).await;
        seed::insert(db, &dec).await;
        sends.push(json!({"task_id": tkt_id, "decision_ids": [dec_id]}));
        pairs.push((item, target));
    }
    let mut round = seed::rec(
        media::ROUND,
        "round-51",
        json!({"type_id": "type-hdr", "type_revision_id": "def-hdr", "context_id": "ctx-51", "title": "Closed 51", "state": "closed", "task_id": "tkt-000", "last_result_sent": {"at": seed::NOW, "sends": sends}}),
    );
    let refs: Vec<(&media::Record, &media::Record)> = pairs.iter().map(|(i, t)| (i, t)).collect();
    let manifest = seed::seed_inline_manifest(db, &round, def, ctx, "man-51", &refs).await;
    round.body["manifest_id"] = json!(manifest.id());
    seed::insert(db, &round).await;
}

async fn check_51_pages(http: &Http, reader: &Reader, sel: &str) -> (String, String) {
    let base = format!("/v1/projects/{sel}/media/rounds/round-51");
    let first = body(http.browser_request(&http.gateway, Method::GET, &base, reader)).await;
    let item = &first["data"]["item"];
    assert_eq!(item["direction_count"], "51");
    assert_eq!(item["directions"].as_array().unwrap().len(), 50);
    let dir_cur = item["more_directions"].as_str().unwrap().to_owned();
    assert_eq!(item["result"]["ticket_count"], "51");
    assert_eq!(item["result"]["tickets"].as_array().unwrap().len(), 50);
    assert_eq!(item["result"]["unsent"], "0");
    let tkt_cur = item["result"]["more_tickets"].as_str().unwrap().to_owned();

    let dir_p2 = body(http.browser_request(
        &http.gateway,
        Method::GET,
        &format!("{base}?directions={dir_cur}"),
        reader,
    ))
    .await;
    assert_eq!(
        dir_p2["data"]["item"]["directions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(dir_p2["data"]["item"]["more_directions"].is_null());

    let tkt_p2 = body(http.browser_request(
        &http.gateway,
        Method::GET,
        &format!("{base}?tickets={tkt_cur}"),
        reader,
    ))
    .await;
    let mut seen: BTreeSet<String> = item["result"]["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect();
    let p2_tickets = tkt_p2["data"]["item"]["result"]["tickets"]
        .as_array()
        .unwrap();
    assert_eq!(p2_tickets.len(), 1);
    assert!(tkt_p2["data"]["item"]["result"]["more_tickets"].is_null());
    seen.insert(p2_tickets[0]["id"].as_str().unwrap().to_owned());
    assert_eq!(seen.len(), 51);
    (dir_cur, tkt_cur)
}

async fn check_swapped_cursors(
    http: &Http,
    reader: &Reader,
    sel: &str,
    dir_cur: &str,
    tkt_cur: &str,
) {
    let base = format!("/v1/projects/{sel}/media/rounds/round-51");
    for query in [
        format!("tickets={dir_cur}"),
        format!("directions={tkt_cur}"),
    ] {
        let resp = http
            .browser_request(
                &http.gateway,
                Method::GET,
                &format!("{base}?{query}"),
                reader,
            )
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT, "{query}");
    }
}

async fn check_no_tickets_capability(http: &Http, reader: &Reader, sel: &str) {
    let base = format!("/v1/projects/{sel}/media/rounds/round-51");
    let hdr = body(http.browser_request(&http.gateway, Method::GET, &base, reader)).await;
    let item = &hdr["data"]["item"];
    assert!(item["summary"]["task"].is_null());
    assert_eq!(item["result"]["ticket_count"], "0");
    assert_eq!(item["result"]["tickets"], json!([]));
    assert!(item["result"]["more_tickets"].is_null());

    let items = body(http.browser_request(
        &http.gateway,
        Method::GET,
        &format!("{base}/items?limit=5"),
        reader,
    ))
    .await;
    for row in items["data"]["rows"].as_array().unwrap() {
        assert!(row["task"].is_null());
    }
}

async fn check_trashed_receipt_destinations_and_etag(
    f: &Fixture,
    http: &Http,
    reader: &Reader,
    sel: &str,
) {
    let base = format!("/v1/projects/{sel}/media/rounds/round-51");
    let resp = http
        .browser_request(&http.gateway, Method::GET, &base, reader)
        .send()
        .await
        .unwrap();
    let etag = resp.headers()[header::ETAG].to_str().unwrap().to_owned();
    let hit = http
        .browser_request(&http.gateway, Method::GET, &base, reader)
        .header(header::IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(hit.status(), StatusCode::NOT_MODIFIED);

    seed::set_ticket_trashed(&f.pool, PROJECT, "tkt-049", true).await;
    seed::set_ticket_trashed(&f.pool, PROJECT, "tkt-050", true).await;
    let after = http
        .browser_request(&http.gateway, Method::GET, &base, reader)
        .header(header::IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::OK);
    let data: Value = serde_json::from_slice(&after.bytes().await.unwrap()).unwrap();
    assert_eq!(data["data"]["item"]["result"]["ticket_count"], "49");
    assert_eq!(
        data["data"]["item"]["result"]["tickets"]
            .as_array()
            .unwrap()
            .len(),
        49
    );
    assert!(data["data"]["item"]["result"]["more_tickets"].is_null());
}

async fn check_closed_round_unsent_and_relinked_item(
    f: &Fixture,
    http: &Http,
    reader: &Reader,
    sel: &str,
) {
    sqlx::query(
        "UPDATE checklist.media_records SET task_id='tkt-051', revision=revision+1,
            details=details::jsonb || jsonb_build_object('task_id','tkt-051')
         WHERE project_id=$1 AND id='item-000' AND family='media_item'",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    let base = format!("/v1/projects/{sel}/media/rounds/round-51");
    let hdr = body(http.browser_request(&http.gateway, Method::GET, &base, reader)).await;
    let result = &hdr["data"]["item"]["result"];
    // While tkt-049 and tkt-050 remain trashed, item-049 and item-050 look identical to
    // ticketless items falling back to visible round ticket tkt-000, so unsent = 1 + 2 = 3.
    assert_eq!(result["unsent"], "3");
    let ids: Vec<&str> = result["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"tkt-000"), "old receipt destination stays");
    assert!(
        !ids.contains(&"tkt-051"),
        "relinked ticket not in old receipt"
    );
    seed::set_ticket_trashed(&f.pool, PROJECT, "tkt-049", false).await;
    seed::set_ticket_trashed(&f.pool, PROJECT, "tkt-050", false).await;
    let restored = body(http.browser_request(&http.gateway, Method::GET, &base, reader)).await;
    assert_eq!(restored["data"]["item"]["result"]["unsent"], "1");
}
