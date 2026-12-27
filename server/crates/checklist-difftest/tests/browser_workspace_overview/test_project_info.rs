use crate::fixtures::Fixture;
use crate::helpers::{
    browser_get, enroll_scoped, get_error, get_json_with_etag, owner_web_get, p1,
};
use crate::net::Http;
use crate::reader::Reader;
use crate::seed::{PROJ_ALPHA, PROJ_ARCHIVED, seed_project_info_fixture};
use checklist_domain::identity::BrowserCapability::*;
use reqwest::StatusCode;
use serde_json::json;

pub(crate) async fn run() {
    let fixture = Fixture::new().await;
    seed_project_info_fixture(&fixture).await;
    let reader = enroll_scoped(&fixture, &[(PROJ_ALPHA, &[ProjectsRead])]).await;
    let (http, _run) = Http::start(&fixture).await;

    let base_path = format!("/v1/projects/{}", p1(PROJ_ALPHA));
    assert_legacy_and_more_exclusivity(&http, &fixture, &reader, &base_path).await;
    assert_audience_filtering_and_etags(&http, &fixture, &reader, &base_path).await;
}

async fn assert_legacy_and_more_exclusivity(
    http: &Http,
    fixture: &Fixture,
    reader: &Reader,
    base_path: &str,
) {
    let (legacy, _) = get_json_with_etag(browser_get(http, reader, base_path)).await;
    let item = &legacy["item"];
    assert_eq!(item["id"], PROJ_ALPHA);
    assert!(item.get("key_prefix").is_none());
    assert!(item.get("required_gates").is_none());
    assert!(item.get("default_view").is_none());

    let (more, _) =
        get_json_with_etag(browser_get(http, reader, &format!("{base_path}?more=1"))).await;
    assert_eq!(more["item"]["default_view"]["group_by"], "epic");
    assert_eq!(more["item"]["default_view"]["order_by"], "priority");
    assert!(more["item"].get("key_prefix").is_none());

    for req in [
        browser_get(http, reader, &format!("{base_path}?view=info&more=1")),
        owner_web_get(http, fixture, &format!("{base_path}?view=info&more=1")),
    ] {
        let (status, _) = get_error(req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

async fn assert_audience_filtering_and_etags(
    http: &Http,
    fixture: &Fixture,
    reader: &Reader,
    base_path: &str,
) {
    let info_path = format!("{base_path}?view=info");
    let (browser_info, browser_etag) =
        get_json_with_etag(browser_get(http, reader, &info_path)).await;
    assert_browser_info(&browser_info);
    assert!(browser_etag.is_some());

    let (owner_info, owner_etag) =
        get_json_with_etag(owner_web_get(http, fixture, &info_path)).await;
    let o_item = &owner_info["item"];
    assert_eq!(o_item["origin"], "Created in Checklist");
    assert_eq!(o_item["workspace_label"], "Alpha Desktop Workspace");
    let cleanup = o_item["cleanup"].as_array().unwrap();
    assert_eq!(cleanup[0], "Closed tickets purge after 15 days");
    assert_eq!(cleanup[1], "Done evidence capture is enabled");
    assert_eq!(cleanup[2], "Archive storage preset: standard");

    verify_etag_revalidation(http, fixture, &info_path, &owner_etag.unwrap()).await;

    let archived_path = format!("/v1/projects/{}?view=info", p1(PROJ_ARCHIVED));
    let (arch_info, _) = get_json_with_etag(owner_web_get(http, fixture, &archived_path)).await;
    assert_eq!(arch_info["item"]["archived"], true);
}

async fn verify_etag_revalidation(http: &Http, fixture: &Fixture, info_path: &str, tag: &str) {
    let not_mod = owner_web_get(http, fixture, info_path)
        .header("If-None-Match", tag)
        .send()
        .await
        .unwrap();
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

    sqlx::query(
        "UPDATE checklist.projects
         SET policy_revision = policy_revision + 1,
             details = jsonb_set(details, '{policy,required_gates}', '[\"review\"]'::jsonb)
         WHERE id = $1",
    )
    .bind(PROJ_ALPHA)
    .execute(&fixture.pool)
    .await
    .unwrap();

    let (refreshed, new_tag) =
        get_json_with_etag(owner_web_get(http, fixture, info_path).header("If-None-Match", tag))
            .await;
    assert_ne!(new_tag.as_deref(), Some(tag));
    assert_eq!(refreshed["item"]["required_gates"], json!(["review"]));
}

fn assert_browser_info(browser_info: &serde_json::Value) {
    let b_item = &browser_info["item"];
    assert_eq!(b_item["key_prefix"], "AL");
    assert_eq!(b_item["symbol"], "moon.stars");
    assert_eq!(
        b_item["required_gates"],
        json!(["review", "human_approval"])
    );
    assert_eq!(b_item["overrides"].as_array().unwrap().len(), 1);
    assert!(b_item.get("origin").is_none());
    assert!(b_item.get("workspace_label").is_none());
    assert!(b_item.get("cleanup").is_none());
}
