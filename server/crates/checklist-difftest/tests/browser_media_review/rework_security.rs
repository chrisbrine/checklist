//! CL-893 Rework Round 2/3 security regressions (Findings 1, 2, 3, 4, 8).

use super::fixtures::{Fixture, PROJECT};
use super::net::{Http, Running, body};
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

struct TestCtx<'a> {
    f: &'a Fixture,
    http: &'a Http,
    sel: &'a str,
}

struct ReworkEnv {
    f: Fixture,
    _stub: ObjectStub,
    edge: EdgeBox,
    http: Http,
    _run: Running,
    held: HeldFixtures,
    sel: String,
    media_only: Reader,
    full: Reader,
}

pub(super) async fn run_rework_security() {
    let env = setup_rework_env().await;
    let ctx = TestCtx { f: &env.f, http: &env.http, sel: &env.sel };
    check_retained_holds_and_no_leak(&ctx, &env.media_only, &env.held).await;
    check_media_only_pictures_and_edge_delivery(&ctx, &env.edge, &env.media_only, &env.held).await;
    check_project_approval_direction_strips_private(&ctx, &env.full).await;
    check_hidden_tickets_unsent_and_etag(&ctx, &env.full).await;
    check_escape_heavy_item_detail(&ctx, &env.full).await;
}

async fn setup_rework_env() -> ReworkEnv {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::ensure_ticket_scaffolding(&f.pool, PROJECT).await;
    let held = seed_held_and_approval_round(&f).await;
    seed_hidden_ticket_round(&f).await;
    let stub = ObjectStub::start().await;
    let edge = EdgeBox::start(&f, &stub, stub.addr()).await;
    let (http, run) = Http::with_options(&f, Some(stub.services(&f)), true).await;
    let sel = browser_selector::encode(PROJECT).unwrap();
    let media_only = reader_with_caps(&f, vec![BrowserCapability::ProjectsRead, BrowserCapability::MediaRead]).await;
    let full = reader::enroll_all(&f).await;
    ReworkEnv { f, _stub: stub, edge, http, _run: run, held, sel, media_only, full }
}

async fn reader_with_caps(f: &Fixture, caps: Vec<BrowserCapability>) -> Reader {
    let reader = reader::enroll_all(f).await;
    let mut scope = reader.set_scope(1);
    scope.projects[0].capabilities = caps;
    f.service.set_browser_reader_scope(&f.operator, scope).await.unwrap();
    reader
}

async fn get_parity(ctx: &TestCtx<'_>, reader: &Reader, route: &str) -> Value {
    let br = body(ctx.http.browser_request(&ctx.http.gateway, Method::GET, route, reader)).await;
    let ow = body(ctx.http.native.get(format!("{}/v1/owner/web{route}", ctx.http.url)).bearer_auth(&ctx.f.owner.access_token)).await;
    assert_eq!(br, ow, "browser/owner parity on {route}");
    br
}

async fn check_retained_holds_and_no_leak(ctx: &TestCtx<'_>, reader: &Reader, held: &HeldFixtures) {
    for route in [
        format!("/v1/projects/{}/media/rounds/r-rw/items?limit=10", ctx.sel),
        format!("/v1/projects/{}/media/rounds/r-rw/items/i-rw", ctx.sel),
    ] {
        let br = get_parity(ctx, reader, &route).await;
        let raw = br.to_string();
        for secret in [&held.active_hold, &held.expired_hold, &held.unavail_hold] {
            assert!(!raw.contains(secret.as_str()), "hold ID leaked in {route}: {raw}");
        }
        let item = if route.ends_with("/i-rw") { &br["data"]["item"]["summary"] } else { &br["data"]["rows"][0] };
        let orig_ids: Vec<&str> = item["originals"].as_array().unwrap().iter().map(|o| o["reference_id"].as_str().unwrap()).collect();
        assert!(orig_ids.contains(&held.active_obj.to_string().as_str()));
        assert!(orig_ids.contains(&held.managed_obj.to_string().as_str()));
        let missing = item["missing"].as_array().unwrap();
        assert_eq!(missing.len(), 2, "{missing:?}");
        assert!(missing.iter().any(|m| m["reason"] == "missing" && m["label"] == "Original file"));
        assert!(missing.iter().any(|m| m["reason"] == "unavailable"));
    }
}

async fn check_media_only_pictures_and_edge_delivery(
    ctx: &TestCtx<'_>,
    edge: &EdgeBox,
    media_only: &Reader,
    held: &HeldFixtures,
) {
    let digest = sha256(seed::CONTENT);
    for (label, oid) in [("managed", held.managed_obj), ("retained-held", held.active_obj)] {
        let lease = resolve_and_lease(ctx.http, media_only, ctx.sel, oid, &digest, 12).await;
        assert_eq!(lease["chunk_sha256"], Digest::hash(&seed::CONTENT[0..12]).to_string(), "{label}");
        let delivered = edge.fetch_range(&lease).await;
        assert_eq!(delivered.status(), StatusCode::PARTIAL_CONTENT, "{label}");
        assert_eq!(delivered.bytes().await.unwrap().as_ref(), &seed::CONTENT[0..12]);
    }
    check_bad_holds_and_revocation(ctx, edge, media_only, held, &digest).await;
}

async fn post_json(http: &Http, reader: &Reader, route: &str, payload: &Value) -> reqwest::Response {
    http.browser_request(&http.gateway, Method::POST, route, reader)
        .header(header::CONTENT_TYPE, "application/json")
        .body(payload.to_string()).send().await.unwrap()
}

async fn resolve_and_lease(http: &Http, reader: &Reader, sel: &str, oid: uuid::Uuid, digest: &str, len: usize) -> Value {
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
    ctx: &TestCtx<'_>,
    edge: &EdgeBox,
    media_only: &Reader,
    held: &HeldFixtures,
    digest: &str,
) {
    let make_req = |oid: uuid::Uuid| {
        json!({
            "kind": "media_original", "project_id": ctx.sel, "round_id": "r-rw",
            "item_id": "i-rw", "target_id": "t-rw", "reference_id": oid,
            "object_version": 1, "sha256": digest
        })
    };
    for bad_oid in [held.expired_obj, held.unavail_obj] {
        let resp = post_json(ctx.http, media_only, wire::RESOLVE, &make_req(bad_oid)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
    let active_lease = resolve_and_lease(ctx.http, media_only, ctx.sel, held.active_obj, digest, 8).await;
    let mut reduced = media_only.set_scope(2);
    reduced.projects[0].capabilities = vec![BrowserCapability::ProjectsRead];
    ctx.f.service.set_browser_reader_scope(&ctx.f.operator, reduced).await.unwrap();
    let denied = post_json(ctx.http, media_only, wire::RESOLVE, &make_req(held.active_obj)).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(edge.fetch_range(&active_lease).await.status(), StatusCode::FORBIDDEN);
}

async fn check_project_approval_direction_strips_private(ctx: &TestCtx<'_>, reader: &Reader) {
    let route = format!("/v1/projects/{}/media/rounds/r-rw", ctx.sel);
    let br = get_parity(ctx, reader, &route).await;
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
    for (id, key) in [("tk-vis", "HT-1"), ("tk-trash", "HT-2"), ("tk-purge", "HT-3"), ("tk-wd", "HT-4"), ("tk-other", "HT-5")] {
        seed::insert_ticket(&f.pool, PROJECT, id, key, id).await;
    }
    seed::set_ticket_trashed(&f.pool, PROJECT, "tk-trash", true).await;
    sqlx::query("UPDATE checklist.tickets SET purged=true, revision=revision+1 WHERE project_id=$1 AND id='tk-purge'")
        .bind(PROJECT).execute(&f.pool).await.unwrap();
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

struct HeaderTags {
    no_tickets: String,
    full: String,
    owner: String,
}

async fn get_header_browser(http: &Http, reader: &Reader, route: &str, inm: Option<&str>) -> (StatusCode, Option<String>, Option<Value>) {
    let mut req = http.browser_request(&http.gateway, Method::GET, route, reader);
    if let Some(tag) = inm { req = req.header(header::IF_NONE_MATCH, tag); }
    decode_conditional(req.send().await.unwrap()).await
}

async fn get_header_owner(ctx: &TestCtx<'_>, route: &str, inm: Option<&str>) -> (StatusCode, Option<String>, Option<Value>) {
    let mut req = ctx.http.native.get(format!("{}/v1/owner/web{route}", ctx.http.url)).bearer_auth(&ctx.f.owner.access_token);
    if let Some(tag) = inm { req = req.header(header::IF_NONE_MATCH, tag); }
    decode_conditional(req.send().await.unwrap()).await
}

async fn decode_conditional(resp: reqwest::Response) -> (StatusCode, Option<String>, Option<Value>) {
    let status = resp.status();
    let tag = resp.headers().get(header::ETAG).map(|v| v.to_str().unwrap().to_owned());
    let bytes = resp.bytes().await.unwrap();
    (status, tag, (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).unwrap()))
}

async fn assert_all_304(
    ctx: &TestCtx<'_>,
    no_tickets: &Reader,
    full: &Reader,
    route: &str,
    tags: &HeaderTags,
    label: &str,
) {
    let (s_nt, _, _) = get_header_browser(ctx.http, no_tickets, route, Some(&tags.no_tickets)).await;
    let (s_fl, _, _) = get_header_browser(ctx.http, full, route, Some(&tags.full)).await;
    let (s_ow, _, _) = get_header_owner(ctx, route, Some(&tags.owner)).await;
    assert_eq!(s_nt, StatusCode::NOT_MODIFIED, "{label}: no_tickets");
    assert_eq!(s_fl, StatusCode::NOT_MODIFIED, "{label}: full");
    assert_eq!(s_ow, StatusCode::NOT_MODIFIED, "{label}: owner");
}

async fn check_hidden_tickets_unsent_and_etag(ctx: &TestCtx<'_>, full: &Reader) {
    let no_tickets = reader_with_caps(ctx.f, vec![BrowserCapability::ProjectsRead, BrowserCapability::MediaRead]).await;
    let route = format!("/v1/projects/{}/media/rounds/r-ht", ctx.sel);
    let tags = assert_initial_header_counts(ctx, &no_tickets, full, &route).await;
    assert_all_304(ctx, &no_tickets, full, &route, &tags, "unchanged").await;
    assert_unrelated_and_hidden_mutations_keep_304(ctx, &no_tickets, full, &route, &tags).await;
    let (t_fl2, t_ow2) = assert_trash_invalidates_etag(ctx, &no_tickets, full, &route, &tags).await;
    assert_restore_invalidates_etag(ctx, full, &route, &t_fl2, &t_ow2).await;
}

async fn assert_initial_header_counts(ctx: &TestCtx<'_>, no_tickets: &Reader, full: &Reader, route: &str) -> HeaderTags {
    let (s_nt, t_nt, b_nt) = get_header_browser(ctx.http, no_tickets, route, None).await;
    assert_eq!(s_nt, StatusCode::OK);
    let j_nt = b_nt.unwrap();
    assert_eq!((&j_nt["data"]["item"]["result"]["unsent"], &j_nt["data"]["item"]["result"]["without_ticket"]), (&json!("0"), &json!("4")));
    let (s_fl, t_fl, b_fl) = get_header_browser(ctx.http, full, route, None).await;
    let (s_ow, t_ow, b_ow) = get_header_owner(ctx, route, None).await;
    assert_eq!((s_fl, s_ow), (StatusCode::OK, StatusCode::OK));
    let j_fl = b_fl.unwrap();
    assert_eq!(j_fl, b_ow.unwrap());
    assert_eq!((&j_fl["data"]["item"]["result"]["unsent"], &j_fl["data"]["item"]["result"]["without_ticket"]), (&json!("2"), &json!("3")));
    HeaderTags { no_tickets: t_nt.unwrap(), full: t_fl.unwrap(), owner: t_ow.unwrap() }
}

async fn assert_unrelated_and_hidden_mutations_keep_304(
    ctx: &TestCtx<'_>,
    no_tickets: &Reader,
    full: &Reader,
    route: &str,
    tags: &HeaderTags,
) {
    for (label, sql) in [
        ("unrelated ticket revision", "UPDATE checklist.tickets SET revision=revision+1 WHERE project_id=$1 AND id='tk-other'"),
        ("trashed ticket revision bump", "UPDATE checklist.tickets SET revision=revision+1 WHERE project_id=$1 AND id='tk-trash'"),
        ("purging already-trashed ticket", "UPDATE checklist.tickets SET purged=true, revision=revision+1 WHERE project_id=$1 AND id='tk-trash'"),
    ] {
        sqlx::query(sql).bind(PROJECT).execute(&ctx.f.pool).await.unwrap();
        assert_all_304(ctx, no_tickets, full, route, tags, label).await;
    }
}

async fn assert_trash_invalidates_etag(
    ctx: &TestCtx<'_>,
    no_tickets: &Reader,
    full: &Reader,
    route: &str,
    tags: &HeaderTags,
) -> (String, String) {
    seed::set_ticket_trashed(&ctx.f.pool, PROJECT, "tk-vis", true).await;
    let (s_nt, _, _) = get_header_browser(ctx.http, no_tickets, route, Some(&tags.no_tickets)).await;
    assert_eq!(s_nt, StatusCode::NOT_MODIFIED, "media-only reader stays 304 on trash");
    let (s_fl, t_fl2, b_fl2) = get_header_browser(ctx.http, full, route, Some(&tags.full)).await;
    let (s_ow, t_ow2, b_ow2) = get_header_owner(ctx, route, Some(&tags.owner)).await;
    assert_eq!((s_fl, s_ow), (StatusCode::OK, StatusCode::OK));
    let (t_fl2, t_ow2) = (t_fl2.unwrap(), t_ow2.unwrap());
    assert_ne!((t_fl2.as_str(), t_ow2.as_str()), (tags.full.as_str(), tags.owner.as_str()));
    let j2 = b_fl2.unwrap();
    assert_eq!(j2, b_ow2.unwrap());
    assert_eq!((&j2["data"]["item"]["result"]["unsent"], &j2["data"]["item"]["result"]["without_ticket"]), (&json!("1"), &json!("4")));
    (t_fl2, t_ow2)
}

async fn assert_restore_invalidates_etag(ctx: &TestCtx<'_>, full: &Reader, route: &str, t_fl2: &str, t_ow2: &str) {
    seed::set_ticket_trashed(&ctx.f.pool, PROJECT, "tk-wd", true).await;
    let j3 = get_parity(ctx, full, route).await;
    assert_eq!((&j3["data"]["item"]["result"]["unsent"], &j3["data"]["item"]["result"]["without_ticket"]), (&json!("0"), &json!("4")));
    seed::set_ticket_trashed(&ctx.f.pool, PROJECT, "tk-vis", false).await;
    let (s_fl4, t_fl4, b_fl4) = get_header_browser(ctx.http, full, route, Some(t_fl2)).await;
    let (s_ow4, t_ow4, b_ow4) = get_header_owner(ctx, route, Some(t_ow2)).await;
    assert_eq!((s_fl4, s_ow4), (StatusCode::OK, StatusCode::OK));
    assert_ne!((t_fl4.as_deref(), t_ow4.as_deref()), (Some(t_fl2), Some(t_ow2)));
    let j4 = b_fl4.unwrap();
    assert_eq!(j4, b_ow4.unwrap());
    assert_eq!((&j4["data"]["item"]["result"]["unsent"], &j4["data"]["item"]["result"]["without_ticket"]), (&json!("1"), &json!("3")));
}

async fn check_escape_heavy_item_detail(ctx: &TestCtx<'_>, full: &Reader) {
    let expected_raw_len = super::rework_security_seed::seed_escape_heavy_item(ctx.f).await;
    let expected = expected_raw_len.to_string();
    let route = format!("/v1/projects/{}/media/rounds/r-esc/items/i-esc", ctx.sel);
    let br = get_parity(ctx, full, &route).await;
    let encoded = serde_json::to_vec(&br).unwrap();
    let cap = checklist_domain::protocol::PAGE_BYTES;
    assert!(encoded.len() <= cap, "reply {} > {cap}", encoded.len());
    let texts = br["data"]["item"]["summary"]["texts"].as_array().unwrap();
    assert_eq!(texts.len(), 8);
    assert!(texts.iter().any(|t| t["truncated"].as_bool() == Some(true)));
    assert!(texts.iter().all(|t| t["size"].as_str() == Some(expected.as_str())));
}
