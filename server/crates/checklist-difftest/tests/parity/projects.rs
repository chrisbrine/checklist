mod search;
mod settings;

use crate::{
    assembly::{Assembly, binding, json_response, send},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_domain::{identity::encode_secret, media_authoring::canonical_query_filter};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled policy routes"
)]
async fn signed_switch_preserves_current_and_historical_custom_policy() {
    settings::signed_switch_preserves_current_and_historical_custom_policy().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled project and command routes"
)]
async fn owner_switch_current_proof_etag_and_exact_receipt() {
    settings::owner_switch_current_proof_etag_and_exact_receipt().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled ticket routes with the Mac filter wire format"
)]
async fn ticket_filters_keep_a_literal_plus_on_both_routes() {
    let server = Assembly::start().await;
    super::tickets::seed_project(&server).await;
    let matching = super::tickets::queued_ticket(&server, "Literal C++ text").await;
    super::tickets::queued_ticket(&server, "Literal C text").await;
    for (path, surface) in [
        ("/v1/tickets".to_owned(), "overview"),
        (format!("/v1/projects/{PROJECT}/tickets"), "tickets"),
    ] {
        let view = json!({"surface":surface,"status_filter":"all","tag_filter":"all",
                          "group_by":"status","order_by":"manual"});
        let filter = wire_filter(&view);
        let owner = &server.db.owner;
        let (_, page) = json_response(
            server.get(&format!("{path}?filter={filter}&text=C++"), owner),
            StatusCode::OK,
        )
        .await;
        let tickets = &page["data"]["tickets_page"];
        assert_eq!(tickets["matched_count"], 1);
        assert_eq!(tickets["tasks"][0]["id"], matching);
        let mut legacy = reqwest::Url::parse("https://example.invalid/").unwrap();
        legacy
            .query_pairs_mut()
            .append_pair("view", &view.to_string())
            .append_pair("text", "Literal C++");
        let legacy_path = format!("{path}?{}", legacy.query().unwrap());
        let (_, legacy) = json_response(server.get(&legacy_path, owner), StatusCode::OK).await;
        assert_eq!(legacy["data"]["tickets_page"]["matched_count"], 1);
        assert_eq!(legacy["data"]["tickets_page"]["tasks"][0]["id"], matching);

        assert_malformed_filters_rejected(&server, owner, &path, &filter).await;
        let both = send(server.get_query(
            &path,
            owner,
            &[("filter", filter), ("view", view.to_string())],
        ))
        .await;
        assert_eq!(both.status(), StatusCode::BAD_REQUEST);
    }
}

async fn assert_malformed_filters_rejected(
    server: &Assembly,
    owner: &checklist_store_identity::Credentials,
    path: &str,
    filter: &str,
) {
    for malformed in [
        format!("{path}?filter={filter}%3D"),
        format!("{path}?filter={filter}&filter={filter}"),
        format!("{path}?filter={}", encode_secret(br#"{"view": {}}"#)),
        format!("{path}?filter={}", encode_secret(br#"{"foreign":{}}"#)),
    ] {
        let reply = send(server.get(&malformed, owner)).await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    }
}

fn wire_filter(view: &Value) -> String {
    encode_secret(&canonical_query_filter(&json!({"view":view})).expect("canonical ticket filter"))
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled Epic query"
)]
async fn epic_selector_returns_the_exact_epic_within_the_project() {
    let server = Assembly::start().await;
    super::tickets::seed_project(&server).await;
    let owner = &server.db.owner;
    let path = format!("/v1/projects/{PROJECT}/epics");
    let (_, result) = json_response(
        server.get_query(&path, owner, &[("epic_id", "epic")]),
        StatusCode::OK,
    )
    .await;
    let groups = result["data"]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["id"], "epic");
    assert!(result["data"].get("next_cursor").is_none());
    let (_, foreign) = json_response(
        server.get_query(
            &format!("/v1/projects/{OTHER_PROJECT}/epics"),
            owner,
            &[("epic_id", "epic")],
        ),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(foreign["error"]["code"], "NOT_FOUND");
    assert_eq!(foreign["error"]["details"]["field"], "epic_id");
    let ambiguous =
        send(server.get_query(&path, owner, &[("epic_id", "epic"), ("key", "ID-E1")])).await;
    assert_eq!(ambiguous.status(), StatusCode::BAD_REQUEST);
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled owner reads"
)]
async fn global_owner_reads_and_cursors_follow_current_project_grants() {
    search::global_owner_reads_and_cursors_follow_current_project_grants().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled project responses"
)]
async fn ticket_cursor_pages_revalidate_scoped_responses() {
    let server = Assembly::start().await;
    super::tickets::seed_project(&server).await;
    super::tickets::queued_ticket(&server, "First").await;
    super::tickets::queued_ticket(&server, "Second").await;
    let owner = &server.db.owner;
    let path = format!("/v1/projects/{PROJECT}/tickets?limit=1");
    let (headers, page) = json_response(server.get(&path, owner), StatusCode::OK).await;
    assert!(page["data"]["next_cursor"].is_string());
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-cache");
    let etag = headers[header::ETAG].clone();
    assert_eq!(
        send(
            server
                .get(&path, owner)
                .header(header::IF_NONE_MATCH, &etag)
        )
        .await
        .status(),
        StatusCode::NOT_MODIFIED
    );
    let (headers, _) = json_response(
        server.get(&path, owner).header(header::IF_NONE_MATCH, "*"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-cache");

    let caps = ["settings_read"];
    let (key, machine) = server.machine(&caps).await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "settings-cache-validator", &caps),
        )
        .await;
    let settings = format!("/v1/projects/{PROJECT}/settings");
    for (resource, caller) in [("/v1/projects", owner), (settings.as_str(), &worker)] {
        let (headers, _) = json_response(
            server
                .get(resource, caller)
                .header(header::IF_NONE_MATCH, "*"),
            StatusCode::OK,
        )
        .await;
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-cache");
        assert_eq!(
            send(
                server
                    .get(resource, caller)
                    .header(header::IF_NONE_MATCH, &headers[header::ETAG])
            )
            .await
            .status(),
            StatusCode::NOT_MODIFIED
        );
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled ticket search"
)]
async fn ticket_note_search_bounds_aggregation_and_preserves_note_order() {
    search::ticket_note_search_bounds_aggregation_and_preserves_note_order().await;
}
