use super::checked_reads::{examples, kept, read, read_native};
use super::fixtures::{Fixture, OTHER_PROJECT, PROJECT};
use super::net::Http;
use super::reader::{self, Reader};
use super::seed;
use axum::http::{StatusCode, header};
use checklist_domain::{browser_selector, protocol::MEDIA_FILTER_BYTES};
use reqwest::Method;
use serde_json::json;

pub(super) async fn check_seven_routes_parity_and_no_private_fields(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
) {
    for (path, _) in examples("browser_media_review", sel) {
        let browser_val = read(http, reader, &path).await;
        let owner_val = read_native(http, f, &path).await;
        assert_eq!(
            browser_val, owner_val,
            "browser vs owner-web parity on {path}"
        );
        kept("browser_media_review", &path, sel, &owner_val);
        let raw = browser_val.to_string();
        assert!(!raw.contains("\"rows\":[]"), "{path} is empty");
        for secret in [
            "host_path",
            "secret_token",
            "transfer_handle",
            "internal_seq",
            "/private/",
        ] {
            assert!(
                !raw.contains(secret),
                "private field {secret} leaked in {path}"
            );
        }
    }
}

pub(super) async fn check_etags_and_cross_round_non_collision(
    http: &Http,
    reader: &Reader,
    sel: &str,
) {
    let p1 = format!("/v1/projects/{sel}/media/rounds/r-1/items/i-1");
    let p2 = format!("/v1/projects/{sel}/media/rounds/r-2/items/i-2");
    let r1 = http
        .browser_request(&http.gateway, Method::GET, &p1, reader)
        .send()
        .await
        .unwrap();
    let r2 = http
        .browser_request(&http.gateway, Method::GET, &p2, reader)
        .send()
        .await
        .unwrap();
    let tag1 = r1.headers()[header::ETAG].to_str().unwrap().to_owned();
    let tag2 = r2.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_ne!(tag1, tag2);
    let hit = http
        .browser_request(&http.gateway, Method::GET, &p1, reader)
        .header(header::IF_NONE_MATCH, &tag1)
        .send()
        .await
        .unwrap();
    assert_eq!(hit.status(), StatusCode::NOT_MODIFIED);
    let miss = http
        .browser_request(&http.gateway, Method::GET, &p2, reader)
        .header(header::IF_NONE_MATCH, &tag1)
        .send()
        .await
        .unwrap();
    assert_eq!(miss.status(), StatusCode::OK);
}

pub(super) async fn check_truncation_and_advice(http: &Http, reader: &Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}/media/rounds/r-1/items/i-1");
    let detail = read(http, reader, &path).await;
    let item = &detail["data"]["item"];
    assert_eq!(
        item["summary"]["title"].as_str().unwrap().chars().count(),
        512
    );
    assert_eq!(item["summary"]["advice_count"], 4);
    assert_eq!(item["summary"]["advised_candidates"], json!([1, 2]));
    assert_eq!(item["advice"].as_array().unwrap().len(), 4);
    assert!(
        item["advice"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["suggestion"]["disposition"] == "excluded")
    );
    let path = format!("/v1/projects/{sel}/media/rounds/r-1");
    let hdr = read(http, reader, &path).await;
    assert_eq!(
        hdr["data"]["item"]["slots"][0]["label"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        120
    );
}

pub(super) async fn check_filters_grouping_and_comma_match(
    http: &Http,
    reader: &Reader,
    sel: &str,
) {
    let filter = seed::b64_url(
        br#"{"group_by":["character","direction"],"suggestions":"has","has_note":true}"#,
    );
    let path = format!("/v1/projects/{sel}/media/rounds/r-1/items?filter={filter}");
    let list = read(http, reader, &path).await;
    assert_eq!(list["data"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(
        list["data"]["rows"][0]["group_path"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let match_q = seed::b64_url(br#"["a,b"]"#);
    let path = format!("/v1/projects/{sel}/media/rounds/r-1/items/i-1/examples?match={match_q}");
    let ex = read(http, reader, &path).await;
    assert_eq!(ex["data"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(ex["data"]["rows"][0]["target_id"], "t-r2");
}

pub(super) async fn check_longest_filter_and_oversized_refusal(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
) {
    let prefix = r#"{"has_note":true,"note_item_ids":["i-1"]"#;
    let pad = " ".repeat(MEDIA_FILTER_BYTES - prefix.len() - 1);
    let legal_json = format!("{prefix}{pad}}}");
    assert_eq!(legal_json.len(), MEDIA_FILTER_BYTES);
    let legal = seed::b64_url(legal_json.as_bytes());
    let path = format!("/v1/projects/{sel}/media/rounds/r-1/items?filter={legal}&limit=50");
    let br = read(http, reader, &path).await;
    let ow = read_native(http, f, &path).await;
    assert_eq!(br, ow);

    let over_json = format!("{prefix}{pad} }}");
    assert_eq!(over_json.len(), MEDIA_FILTER_BYTES + 1);
    let over = seed::b64_url(over_json.as_bytes());
    assert_bad_filters_refused(http, f, reader, sel, &over).await;
}

async fn assert_bad_filters_refused(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
    over: &str,
) {
    let routes = [
        format!("/v1/projects/{sel}/media/rounds/r-1/items?filter={over}"),
        format!("/v1/projects/{sel}/media/rounds/r-1/items?filter=eyJ9"),
        format!("/v1/projects/{sel}/media/rounds/r-1/counts?filter=eyJ9"),
        format!("/v1/projects/{sel}/media/rounds/r-1/items?filter=eyJ1bmtub3duIjoxfQ"),
        format!("/v1/projects/{sel}/media/rounds/r-1/counts?filter=eyJ1bmtub3duIjoxfQ"),
    ];
    for route in routes {
        let br = http
            .browser_request(&http.gateway, Method::GET, &route, reader)
            .send()
            .await
            .unwrap();
        assert_eq!(br.status(), StatusCode::BAD_REQUEST, "browser {route}");
        let ow = http
            .native
            .get(format!("{}/v1/owner/web{route}", http.url))
            .bearer_auth(&f.owner.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(ow.status(), StatusCode::BAD_REQUEST, "owner {route}");
    }
}

pub(super) async fn check_scope_refusals_and_revocation(f: &Fixture, http: &Http, sel: &str) {
    let full = reader::enroll_all(f).await;
    check_media_write_switch(f, http, &full).await;
    let unknown_sel = browser_selector::encode("unknown-media-project").unwrap();
    let forbidden = http
        .browser_request(
            &http.gateway,
            Method::GET,
            &format!("/v1/projects/{unknown_sel}/media/types"),
            &full,
        )
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let other_sel = browser_selector::encode(OTHER_PROJECT).unwrap();
    for path in [
        format!("/v1/projects/{other_sel}/media/rounds/r-1"),
        format!("/v1/projects/{sel}/media/rounds/r-1/items/i-2"),
        format!("/v1/projects/{sel}/media/rounds/r-deleting"),
    ] {
        let resp = http
            .browser_request(&http.gateway, Method::GET, &path, &full)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }

    f.service
        .revoke_browser_reader(&f.operator, full.revoke())
        .await
        .unwrap();
    let revoked = http
        .browser_request(
            &http.gateway,
            Method::GET,
            &format!("/v1/projects/{sel}/media/types"),
            &full,
        )
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
}

fn media_methods() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = checklist_store_media_authoring::METHODS
        .iter()
        .map(|m| m.name())
        .chain(
            checklist_store_media_intake::METHODS
                .iter()
                .map(|m| m.name()),
        )
        .chain(
            checklist_store_media_decisions::METHODS
                .iter()
                .map(|m| m.name()),
        )
        .collect();
    names.sort_unstable();
    names.dedup();
    assert!(
        names.len() >= 25,
        "expected complete media method inventory"
    );
    names
}

async fn check_media_write_switch(f: &Fixture, http: &Http, reader: &Reader) {
    let (read_only, _run) = Http::start(f).await;
    for method in media_methods() {
        let path = format!("/v1/commands/{method}");
        let disabled = read_only.browser_request(&read_only.gateway, Method::POST, &path, reader);
        assert_media_refusal(disabled, &path, StatusCode::FORBIDDEN).await;

        // A paired Web owner reaches command validation, which requires a command ID.
        let owner = http.browser_request(&http.gateway, Method::POST, &path, reader);
        assert_media_refusal(owner, &path, StatusCode::BAD_REQUEST).await;
    }
}

pub(super) async fn check_every_media_command_refused_for_browser(http: &Http, reader: &Reader) {
    for method in media_methods() {
        let path = format!("/v1/commands/{method}");
        let published = http.browser_request(&http.native, Method::POST, &path, reader);
        assert_media_refusal(published, &path, StatusCode::FORBIDDEN).await;
        let anonymous = http.gateway.post(format!("{}{path}", http.url));
        assert_media_refusal(anonymous, &path, StatusCode::UNAUTHORIZED).await;
    }
}

async fn assert_media_refusal(request: reqwest::RequestBuilder, path: &str, expected: StatusCode) {
    let resp = request
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"project_id": PROJECT, "args": {}}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), expected, "{path}");
    if expected == StatusCode::BAD_REQUEST {
        let body: serde_json::Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "INVALID_INPUT", "{path}");
    }
}
