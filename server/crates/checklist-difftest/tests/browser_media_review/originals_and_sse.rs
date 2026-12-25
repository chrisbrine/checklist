use super::fixtures::{Fixture, PROJECT};
use super::net::{Http, body};
use super::originals_seed::{ObjectStub, PictureIds, seed_picture_states};
use super::reader::{self, Reader};
use super::seed;
use axum::http::{StatusCode, header};
use checklist_domain::{
    browser_media as wire, browser_selector,
    identity::{BrowserCapability, Digest},
    media_authoring::sha256,
};
use checklist_store_events::{EventDraft, finish_transaction};
use reqwest::Method;
use serde_json::json;
use uuid::Uuid;

pub(super) async fn run_originals_and_sse() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let ids = seed_picture_states(&f).await;
    let stub = ObjectStub::start().await;
    let reader = reader::enroll_all(&f).await;
    let no_media = reader_without_media(&f).await;
    let (http, _run) = Http::with_objects(&f, Some(stub.services(&f))).await;
    let sel = browser_selector::encode(PROJECT).unwrap();

    check_allowed_pictures(&http, &reader, &sel, &ids).await;
    check_refused_pictures(&http, &reader, &sel, &ids).await;
    check_sse_media_notifications(&f, &http, &reader, &no_media).await;
}

async fn check_allowed_pictures(http: &Http, reader: &Reader, sel: &str, ids: &PictureIds) {
    let digest = sha256(seed::CONTENT);
    for (round, item, target, oid) in [
        ("r-open", "i-open", "t-open", ids.open_decided),
        ("r-open", "i-open", "t-hist", ids.historical),
        ("r-closed", "i-closed", "t-closed", ids.closed),
        ("r-canc", "i-canc", "t-canc", ids.canceled),
        ("r-arch", "i-arch", "t-arch", ids.archived),
    ] {
        let req = json!({
            "kind": "media_original", "project_id": sel, "round_id": round,
            "item_id": item, "target_id": target, "reference_id": oid,
            "object_version": 1, "sha256": digest
        });
        let resolved = body(
            http.browser_request(&http.gateway, Method::POST, wire::RESOLVE, reader)
                .header(header::CONTENT_TYPE, "application/json")
                .body(req.to_string()),
        )
        .await;
        assert_eq!(
            resolved["data"]["representation"], "original",
            "{round}/{target}"
        );

        let mut lease_req = req.clone();
        lease_req.as_object_mut().unwrap().remove("kind");
        lease_req["representation"] = json!("lease");
        lease_req["offset"] = json!(0);
        lease_req["length"] = json!(8);
        let leased = body(
            http.browser_request(&http.gateway, Method::POST, wire::ORIGINAL, reader)
                .header(header::CONTENT_TYPE, "application/json")
                .body(lease_req.to_string()),
        )
        .await;
        assert_eq!(
            leased["data"]["chunk_sha256"],
            Digest::hash(&seed::CONTENT[0..8]).to_string(),
            "{round}/{target}"
        );
    }
}

async fn check_refused_pictures(http: &Http, reader: &Reader, sel: &str, ids: &PictureIds) {
    let digest = sha256(seed::CONTENT);
    let bad_cases = [
        (
            "r-del-i",
            "i-del",
            "t-del",
            ids.deleted_item,
            1,
            digest.as_str(),
        ),
        (
            "r-deling",
            "i-deling",
            "t-deling",
            ids.deleting_round,
            1,
            digest.as_str(),
        ),
        (
            "r-unready",
            "i-unready",
            "t-unready",
            ids.unready_draft,
            1,
            digest.as_str(),
        ),
        (
            "r-open",
            "i-open",
            "t-open",
            ids.open_decided,
            2,
            digest.as_str(),
        ),
        (
            "r-open",
            "i-open",
            "t-open",
            ids.open_decided,
            1,
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
    ];
    for (round, item, target, oid, ver, sha) in bad_cases {
        let req = json!({
            "kind": "media_original", "project_id": sel, "round_id": round,
            "item_id": item, "target_id": target, "reference_id": oid,
            "object_version": ver, "sha256": sha
        });
        let resp = http
            .browser_request(&http.gateway, Method::POST, wire::RESOLVE, reader)
            .header(header::CONTENT_TYPE, "application/json")
            .body(req.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{round}/{target}");
    }
}

async fn reader_without_media(f: &Fixture) -> Reader {
    let reader = reader::enroll_all(f).await;
    let mut scope = reader.set_scope(1);
    scope.projects[0].capabilities = vec![
        BrowserCapability::ProjectsRead,
        BrowserCapability::NeedsYouRead,
        BrowserCapability::EventsRead,
    ];
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    reader
}

async fn check_sse_media_notifications(f: &Fixture, http: &Http, full: &Reader, no_media: &Reader) {
    let boot_full =
        body(http.browser_request(&http.gateway, Method::GET, "/v1/workspace/bootstrap", full))
            .await;
    let cur_full = boot_full["event_cursor"].as_str().unwrap();
    let boot_no = body(http.browser_request(
        &http.gateway,
        Method::GET,
        "/v1/workspace/bootstrap",
        no_media,
    ))
    .await;
    let cur_no = boot_no["event_cursor"].as_str().unwrap();

    let kinds = [
        ("media_review_type", "project"),
        ("media_review_context", "owner"),
        ("media_round", "owner"),
        ("media_item", "project"),
        ("media_intake", "project"),
    ];
    let drafts: Vec<EventDraft> = kinds
        .iter()
        .map(|(kind, vis)| EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(PROJECT.into()),
            entity_id: Some(format!("ent-{kind}")),
            actor: "fixture".into(),
            kind: "updated".into(),
            entity_kind: Some((*kind).into()),
            entity_revision: Some(1),
            visibility: (*vis).into(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({}),
        })
        .collect();
    finish_transaction(f.pool.begin().await.unwrap(), drafts, false)
        .await
        .unwrap();

    let text_full = read_sse_replay(http, full, cur_full).await;
    assert_eq!(text_full.matches("\"media\"").count(), 5, "{text_full}");
    assert!(
        text_full.contains("\"projections\":[\"needs_you\",\"media\"]"),
        "media_review_type/round/item pair needs_you + media: {text_full}"
    );
    let text_no = read_sse_replay(http, no_media, cur_no).await;
    assert!(
        !text_no.contains("\"media\""),
        "reader without MediaRead must not get media: {text_no}"
    );
    assert_eq!(
        text_no.matches("\"needs_you\"").count(),
        3,
        "needs_you gets 3 media kinds: {text_no}"
    );
}

async fn read_sse_replay(http: &Http, reader: &Reader, cursor: &str) -> String {
    let mut resp = http
        .browser_request(&http.gateway, Method::GET, "/v1/events", reader)
        .header("Last-Event-ID", cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut out = String::new();
    while let Some(chunk) = resp.chunk().await.unwrap() {
        out.push_str(std::str::from_utf8(&chunk).unwrap());
        if out.contains("event: ready\n") {
            break;
        }
    }
    out
}
