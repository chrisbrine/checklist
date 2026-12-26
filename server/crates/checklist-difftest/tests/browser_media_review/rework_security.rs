//! CL-893 Rework Round 2 security regressions (Findings 1, 2, 3, 4).

use super::fixtures::{Fixture, PROJECT};
use super::net::{Http, body};
use super::originals_seed::ObjectStub;
use super::reader::{self, Reader};
use super::rework_security_seed::{EdgeBox, HeldFixtures, seed_held_and_approval_round};
use super::seed;
use axum::http::{StatusCode, header};
use checklist_domain::{
    browser_media as wire, browser_selector,
    identity::{BrowserCapability, Digest},
    media_authoring::sha256,
};
use checklist_store_media_authoring as media;
use reqwest::Method;
use serde_json::{Value, json};

pub(super) async fn run_rework_security() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::ensure_ticket_scaffolding(&f.pool, PROJECT).await;
    let held = seed_held_and_approval_round(&f).await;
    seed_hidden_ticket_round(&f).await;

    let stub = ObjectStub::start().await;
    let edge = EdgeBox::start(&f, &stub, stub.addr()).await;
    let (http, _run) = Http::with_options(&f, Some(stub.services(&f)), true).await;
    let sel = browser_selector::encode(PROJECT).unwrap();
    let media_only = reader_with_caps(
        &f,
        vec![BrowserCapability::ProjectsRead, BrowserCapability::MediaRead],
    )
    .await;
    let full = reader::enroll_all(&f).await;

    check_retained_holds_and_no_leak(&http, &f, &media_only, &sel, &held).await;
    check_media_only_pictures_and_edge_delivery(&f, &http, &edge, &media_only, &sel, &held).await;
    check_project_approval_direction_strips_private(&http, &f, &full, &sel).await;
    check_hidden_tickets_unsent_and_etag(&f, &http, &full, &media_only, &sel).await;
    check_escape_heavy_item_detail(&f, &http, &full, &sel).await;
}

async fn reader_with_caps(f: &Fixture, caps: Vec<BrowserCapability>) -> Reader {
    let reader = reader::enroll_all(f).await;
    let mut scope = reader.set_scope(1);
    scope.projects[0].capabilities = caps;
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    reader
}

async fn get_parity(http: &Http, f: &Fixture, reader: &Reader, route: &str) -> Value {
    let br = body(http.browser_request(&http.gateway, Method::GET, route, reader)).await;
    let ow = body(
        http.native
            .get(format!("{}/v1/owner/web{route}", http.url))
            .bearer_auth(&f.owner.access_token),
    )
    .await;
    assert_eq!(br, ow, "browser/owner parity on {route}");
    br
}

async fn check_retained_holds_and_no_leak(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
    held: &HeldFixtures,
) {
    for route in [
        format!("/v1/projects/{sel}/media/rounds/r-rw/items?limit=10"),
        format!("/v1/projects/{sel}/media/rounds/r-rw/items/i-rw"),
    ] {
        let br = get_parity(http, f, reader, &route).await;
        let raw = br.to_string();
        for secret in [&held.active_hold, &held.expired_hold, &held.unavail_hold] {
            assert!(!raw.contains(secret.as_str()), "hold ID leaked in {route}: {raw}");
        }
        let item = if route.ends_with("/i-rw") {
            &br["data"]["item"]["summary"]
        } else {
            &br["data"]["rows"][0]
        };
        let orig_ids: Vec<&str> = item["originals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["reference_id"].as_str().unwrap())
            .collect();
        assert!(orig_ids.contains(&held.active_obj.to_string().as_str()));
        assert!(orig_ids.contains(&held.managed_obj.to_string().as_str()));
        let missing = item["missing"].as_array().unwrap();
        assert_eq!(missing.len(), 2, "{missing:?}");
        assert!(missing.iter().any(|m| m["reason"] == "missing" && m["label"] == "Original file"));
        assert!(missing.iter().any(|m| m["reason"] == "unavailable"));
    }
}

async fn check_media_only_pictures_and_edge_delivery(
    f: &Fixture,
    http: &Http,
    edge: &EdgeBox,
    media_only: &Reader,
    sel: &str,
    held: &HeldFixtures,
) {
    let digest = sha256(seed::CONTENT);
    for (label, oid) in [("managed", held.managed_obj), ("retained-held", held.active_obj)] {
        let lease = resolve_and_lease(http, media_only, sel, oid, &digest, 12).await;
        assert_eq!(lease["chunk_sha256"], Digest::hash(&seed::CONTENT[0..12]).to_string(), "{label}");
        let delivered = edge.fetch_range(&lease).await;
        assert_eq!(delivered.status(), StatusCode::PARTIAL_CONTENT, "{label}");
        assert_eq!(delivered.bytes().await.unwrap().as_ref(), &seed::CONTENT[0..12]);
    }
    check_bad_holds_and_revocation(f, http, edge, media_only, sel, held, &digest).await;
}

async fn post_json(http: &Http, reader: &Reader, route: &str, payload: &Value) -> reqwest::Response {
    http.browser_request(&http.gateway, Method::POST, route, reader)
        .header(header::CONTENT_TYPE, "application/json")
        .body(payload.to_string())
        .send()
        .await
        .unwrap()
}

async fn resolve_and_lease(
    http: &Http,
    reader: &Reader,
    sel: &str,
    oid: uuid::Uuid,
    digest: &str,
    len: usize,
) -> Value {
    let base = json!({
        "project_id": sel, "round_id": "r-rw", "item_id": "i-rw", "target_id": "t-rw",
        "reference_id": oid, "object_version": 1, "sha256": digest
    });
    let mut res_body = base.clone();
    res_body["kind"] = json!("media_original");
    let res = post_json(http, reader, wire::RESOLVE, &res_body).await;
    assert_eq!(res.status(), StatusCode::OK);
    let resolved: Value = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
    assert_eq!(resolved["data"]["representation"], "original");

    let mut lease_body = base;
    lease_body["representation"] = json!("lease");
    lease_body["offset"] = json!(0);
    lease_body["length"] = json!(len);
    let lease_res = post_json(http, reader, wire::ORIGINAL, &lease_body).await;
    assert_eq!(lease_res.status(), StatusCode::OK);
    let leased: Value = serde_json::from_slice(&lease_res.bytes().await.unwrap()).unwrap();
    leased["data"].clone()
}

async fn check_bad_holds_and_revocation(
    f: &Fixture,
    http: &Http,
    edge: &EdgeBox,
    media_only: &Reader,
    sel: &str,
    held: &HeldFixtures,
    digest: &str,
) {
    let make_req = |oid: uuid::Uuid| {
        json!({
            "kind": "media_original", "project_id": sel, "round_id": "r-rw",
            "item_id": "i-rw", "target_id": "t-rw", "reference_id": oid,
            "object_version": 1, "sha256": digest
        })
    };
    for bad_oid in [held.expired_obj, held.unavail_obj] {
        assert_eq!(post_json(http, media_only, wire::RESOLVE, &make_req(bad_oid)).await.status(), StatusCode::NOT_FOUND);
    }
    let active_lease = resolve_and_lease(http, media_only, sel, held.active_obj, digest, 8).await;
    let mut reduced = media_only.set_scope(2);
    reduced.projects[0].capabilities = vec![BrowserCapability::ProjectsRead];
    f.service.set_browser_reader_scope(&f.operator, reduced).await.unwrap();
    assert_eq!(post_json(http, media_only, wire::RESOLVE, &make_req(held.active_obj)).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(edge.fetch_range(&active_lease).await.status(), StatusCode::FORBIDDEN);
}

async fn check_project_approval_direction_strips_private(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
) {
    let route = format!("/v1/projects/{sel}/media/rounds/r-rw");
    let br = get_parity(http, f, reader, &route).await;
    let text = br["data"]["item"]["directions"][0]["text"].as_str().unwrap();
    assert!(text.contains("Keep sprite proportions crisp"), "{text}");
    assert!(text.contains("Silhouette rule"), "{text}");
    assert!(text.contains("Strong outline contrast"), "{text}");
    for leaked in [
        "secret-principal-999",
        "approved_by",
        "approved_at",
        "human_ui",
        "PRIVATE-MARKER-XYZ",
        "nested_private",
        "pin-secret-1",
    ] {
        assert!(!text.contains(leaked), "leaked {leaked} in {text}");
    }
}

async fn seed_hidden_ticket_round(f: &Fixture) {
    for (id, key) in [("tk-vis", "HT-1"), ("tk-trash", "HT-2"), ("tk-purge", "HT-3"), ("tk-wd", "HT-4")] {
        seed::insert_ticket(&f.pool, PROJECT, id, key, id).await;
    }
    seed::set_ticket_trashed(&f.pool, PROJECT, "tk-trash", true).await;
    sqlx::query("UPDATE checklist.tickets SET purged=true, revision=revision+1 WHERE project_id=$1 AND id='tk-purge'")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut db = f.pool.begin().await.unwrap();
    let (_, def) = seed::seed_type_and_def(&mut db, PROJECT, "type-ht", "def-ht", "Hidden Tickets", seed::default_schema("type-ht")).await;
    let ctx = super::examples_seed::insert_snapshot_ctx(&mut db, "ctx-ht", "r-ht", "def-ht").await;
    let pairs = seed_hidden_ticket_items(&mut db).await;
    let round_body = json!({
        "type_id": "type-ht", "type_revision_id": "def-ht", "context_id": "ctx-ht",
        "title": "Hidden Ticket Round", "state": "closed",
        "last_result_sent": {"at": seed::NOW, "sends": [{"task_id": "tk-wd", "decision_ids": ["d-hi-wd"]}]}
    });
    let mut round = seed::rec(media::ROUND, "r-ht", round_body);
    let refs: Vec<_> = pairs.iter().map(|(i, t)| (i, t)).collect();
    let manifest_id = seed::seed_inline_manifest(&mut db, &round, &def, &ctx, "man-ht", &refs).await.id().to_owned();
    round.body["manifest_id"] = json!(manifest_id);
    seed::insert(&mut db, &round).await;
    db.commit().await.unwrap();
}

async fn seed_hidden_ticket_items(db: &mut sqlx::PgConnection) -> Vec<(media::Record, media::Record)> {
    let specs = [
        ("hi-none", None, "accepted"),
        ("hi-vis", Some("tk-vis"), "accepted"),
        ("hi-trash", Some("tk-trash"), "accepted"),
        ("hi-purge", Some("tk-purge"), "accepted"),
        ("hi-wd", Some("tk-wd"), "withdrawn"),
    ];
    let mut pairs = Vec::with_capacity(specs.len());
    for (idx, (iid, tid, disp)) in specs.iter().enumerate() {
        let (target_id, dec_id) = (format!("t-{iid}"), format!("d-{iid}"));
        let (basis, b64) = seed::basis_pair(iid);
        let mut ij = json!({"round_id": "r-ht", "state": "published", "title": iid, "order": idx, "last_decision_id": dec_id});
        if let Some(t) = tid {
            ij["task_id"] = json!(t);
        }
        let item = seed::rec(media::ITEM, iid, ij);
        let tgt = seed::rec(
            media::TARGET,
            &target_id,
            json!({"round_id": "r-ht", "item_id": iid, "title": iid, "type_revision_id": "def-ht", "context_id": "ctx-ht", "publication_ready": true, "review_basis_signature": basis, "review_basis_base64": b64, "candidate_ids": [], "metadata": {}}),
        );
        let dec = seed::rec(
            "media_owner_decision",
            &dec_id,
            json!({"round_id": "r-ht", "item_id": iid, "target_id": target_id, "disposition": disp, "note": "", "review_basis_signature": basis}),
        );
        seed::insert(db, &item).await;
        seed::insert(db, &tgt).await;
        seed::insert(db, &dec).await;
        pairs.push((item, tgt));
    }
    pairs
}

async fn check_hidden_tickets_unsent_and_etag(
    f: &Fixture,
    http: &Http,
    full: &Reader,
    _revoked: &Reader,
    sel: &str,
) {
    let no_tickets = reader_with_caps(
        f,
        vec![BrowserCapability::ProjectsRead, BrowserCapability::MediaRead],
    )
    .await;
    let route = format!("/v1/projects/{sel}/media/rounds/r-ht");
    // Without TicketsRead: all 4 decided items look ticketless; withdrawn item sent to tk-wd is hidden.
    let nt = body(http.browser_request(&http.gateway, Method::GET, &route, &no_tickets)).await;
    assert_eq!(nt["data"]["item"]["result"]["unsent"], "0");
    assert_eq!(nt["data"]["item"]["result"]["without_ticket"], "4");

    // With TicketsRead: hi-vis (unsent=1) + hi-wd withdrawal (unsent=1) => unsent=2; none+trash+purge => without_ticket=3.
    let r1 = http
        .browser_request(&http.gateway, Method::GET, &route, full)
        .send()
        .await
        .unwrap();
    let etag1 = r1.headers()[header::ETAG].to_str().unwrap().to_owned();
    let j1: Value = serde_json::from_slice(&r1.bytes().await.unwrap()).unwrap();
    assert_eq!(j1["data"]["item"]["result"]["unsent"], "2");
    assert_eq!(j1["data"]["item"]["result"]["without_ticket"], "3");

    // Trashing item-linked tk-vis invalidates ETag and moves hi-vis from unsent to without_ticket.
    seed::set_ticket_trashed(&f.pool, PROJECT, "tk-vis", true).await;
    let r2 = http
        .browser_request(&http.gateway, Method::GET, &route, full)
        .header(header::IF_NONE_MATCH, &etag1)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK, "trashing item ticket must bust ETag");
    let etag2 = r2.headers()[header::ETAG].to_str().unwrap().to_owned();
    let j2: Value = serde_json::from_slice(&r2.bytes().await.unwrap()).unwrap();
    assert_eq!(j2["data"]["item"]["result"]["unsent"], "1");
    assert_eq!(j2["data"]["item"]["result"]["without_ticket"], "4");

    // Trashing withdrawn baseline tk-wd drops unsent to 0; restoring tk-vis busts ETag again.
    seed::set_ticket_trashed(&f.pool, PROJECT, "tk-wd", true).await;
    let j3 = body(http.browser_request(&http.gateway, Method::GET, &route, full)).await;
    assert_eq!(j3["data"]["item"]["result"]["unsent"], "0");
    assert_eq!(j3["data"]["item"]["result"]["without_ticket"], "4");

    seed::set_ticket_trashed(&f.pool, PROJECT, "tk-vis", false).await;
    let r4 = http
        .browser_request(&http.gateway, Method::GET, &route, full)
        .header(header::IF_NONE_MATCH, &etag2)
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::OK, "restoring item ticket must bust ETag");
}

async fn check_escape_heavy_item_detail(f: &Fixture, http: &Http, full: &Reader, sel: &str) {
    let expected_raw_len = super::rework_security_seed::seed_escape_heavy_item(f).await;
    let route = format!("/v1/projects/{sel}/media/rounds/r-esc/items/i-esc");
    let br = get_parity(http, f, full, &route).await;
    let encoded = serde_json::to_vec(&br).unwrap();
    let cap = checklist_domain::protocol::PAGE_BYTES;
    assert!(encoded.len() <= cap, "reply {} > {cap}", encoded.len());
    let texts = br["data"]["item"]["summary"]["texts"].as_array().unwrap();
    assert_eq!(texts.len(), 8);
    assert!(texts.iter().any(|t| t["truncated"] == true));
    assert!(texts.iter().all(|t| t["size"] == expected_raw_len.to_string()));
}
