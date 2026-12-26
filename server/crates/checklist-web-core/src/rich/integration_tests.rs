use super::*;
use serde_json::json;

const PROJECT: &str = r#"{"project_id":"project"}"#;
const TICKET: &str = r#"{"project_id":"project","parent_id":"ticket"}"#;

fn base_ticket() -> serde_json::Value {
    json!({
        "id": "ticket", "project_id": "project", "key": "CL-1", "title": "Fix crash",
        "revision": "3", "status_id": "q", "status_name": "Queued", "status_category": "queued",
        "kind": "bug", "readiness": "draft", "priority": "high", "epic_id": null, "triage_id": null,
        "planned_assignee": null, "actual_assignee": null, "waiting_for_resource": null,
        "active_progress": null, "active_progress_truncated": null, "tags": [], "archived": false,
        "updated_at": null, "order": null
    })
}

#[test]
fn rich_ticket_page_preserves_source_badge_and_sources_facet() {
    let mut ticket = base_ticket();
    ticket["source"] = json!({
        "provider_id": "github", "provider_name": "GitHub", "category": "code_host",
        "short_ref": "#42", "external_key": "acme/sudoku#42", "normalized_state": "open",
        "state_label": "Open", "url": "https://github.com/acme/sudoku/issues/42",
        "visibility": "public", "observed_at": "2026-12-26T16:10:00Z",
        "more_count": 1, "update_failed": false, "secret_token": "strip-me"
    });
    let body = json!({"data":{"schema_version":1,"tickets_page":{"project_id":"project",
        "units":[{"kind":"ticket","ticket":ticket}],
        "counts":{"scoped":"1","matched":"1","categories":[{"category":"queued","count":"1"}]},
        "facets":{"statuses":[],"tags":[],"epics":[],"triages":[],
            "sources":[{"id":"github","name":"GitHub","count":4},{"id":"sentry","name":"Sentry","count":2}]},
        "has_more":false,"next_cursor":null}}})
    .to_string();
    let decoded: serde_json::Value =
        serde_json::from_str(&decode_rich_tickets(&body, PROJECT).unwrap()).unwrap();
    let src = &decoded["tickets_page"]["units"][0]["ticket"]["source"];
    assert_eq!(src["provider_id"], "github");
    assert_eq!(src["external_key"], "acme/sudoku#42");
    assert_eq!(src["normalized_state"], "open");
    assert_eq!(src["more_count"], 1);
    assert!(src.get("secret_token").is_none());
    assert_eq!(
        decoded["tickets_page"]["facets"]["sources"],
        json!([{"id":"github","name":"GitHub","count":4},{"id":"sentry","name":"Sentry","count":2}])
    );
}

#[test]
fn rich_ticket_page_omits_sources_for_older_servers_and_refuses_bad_sources() {
    let legacy = json!({"data":{"schema_version":1,"tickets_page":{"project_id":"project",
        "units":[{"kind":"ticket","ticket":base_ticket()}],
        "counts":{"scoped":"1","matched":"1","categories":[]},
        "facets":{"statuses":[],"tags":[],"epics":[],"triages":[]},
        "has_more":false,"next_cursor":null}}})
    .to_string();
    let decoded: serde_json::Value =
        serde_json::from_str(&decode_rich_tickets(&legacy, PROJECT).unwrap()).unwrap();
    assert!(decoded["tickets_page"]["facets"].get("sources").is_none());
    assert!(
        decoded["tickets_page"]["units"][0]["ticket"]
            .get("source")
            .is_none()
    );

    let bad_facet = json!({"data":{"schema_version":1,"tickets_page":{"project_id":"project",
        "units":[],"counts":{"scoped":"0","matched":"0","categories":[]},
        "facets":{"statuses":[],"tags":[],"epics":[],"triages":[],
            "sources":[{"id":"BAD ID","name":"GitHub","count":1}]},
        "has_more":false,"next_cursor":null}}})
    .to_string();
    assert!(decode_rich_tickets(&bad_facet, PROJECT).is_err());

    let mut bad_ticket = base_ticket();
    bad_ticket["source"] = json!({
        "provider_id": "github", "provider_name": "GitHub", "category": "bogus",
        "short_ref": "#1", "external_key": "a/b#1", "state_label": "Open"
    });
    let bad_row = json!({"data":{"schema_version":1,"tickets_page":{"project_id":"project",
        "units":[{"kind":"ticket","ticket":bad_ticket}],
        "counts":{"scoped":"1","matched":"1","categories":[]},
        "facets":{"statuses":[],"tags":[],"epics":[],"triages":[]},
        "has_more":false,"next_cursor":null}}})
    .to_string();
    assert!(decode_rich_tickets(&bad_row, PROJECT).is_err());
}

#[test]
fn ticket_detail_preserves_external_refs_with_host_and_minimal_providers() {
    let body = json!({"data":{"schema_version":1,"item":{
        "summary": base_ticket(), "brief": "Details", "acceptance": [], "evidence": null,
        "external_refs": [{
            "provider_id": "gitea", "provider_name": "Gitea", "category": "code_host",
            "host": "git.nalgrove.home.arpa:3000", "external_key": "fleet/app#7", "short_ref": "#7",
            "url": "https://git.nalgrove.home.arpa:3000/fleet/app/issues/7",
            "relation": "imported", "normalized_state": "open", "state_label": "Open",
            "observed_at": "2026-12-26T16:10:00Z", "visibility": "private",
            "planned": {"on_done_text": "Close issue", "on_cancel_text": "Post a comment"},
            "last_receipt": {"state": "failed", "text": "Could not update", "at": "2026-12-26T16:12:00Z", "reason_code": "provider_unreachable"},
            "vault_secret_name": "NEVER_EXPOSE"
        }],
        "providers": [{
            "id": "gitea", "display_name": "Gitea", "category": "code_host",
            "item_noun": {"singular": "issue", "plural": "issues"},
            "scope_noun": {"singular": "repository", "plural": "repositories"},
            "host": {"mode": "configurable"},
            "host_allowlist_templates": ["{host}"],
            "credential_ciphertext": "strip-me"
        }]
    }}})
    .to_string();
    let decoded: serde_json::Value =
        serde_json::from_str(&decode_ticket_detail(&body, TICKET).unwrap()).unwrap();
    let item = &decoded["item"];
    assert_eq!(
        item["external_refs"][0]["host"],
        "git.nalgrove.home.arpa:3000"
    );
    assert_eq!(
        item["external_refs"][0]["last_receipt"]["reason_code"],
        "provider_unreachable"
    );
    assert!(item["external_refs"][0].get("vault_secret_name").is_none());
    assert_eq!(item["providers"][0]["host"]["mode"], "configurable");
    assert_eq!(
        item["providers"][0]["host_allowlist_templates"],
        json!(["{host}"])
    );
    assert!(item["providers"][0].get("credential_ciphertext").is_none());
}

#[test]
fn change_decoder_accepts_project_and_installation_integration_events() {
    let scope = json!({"allowed_projects": ["p1"]}).to_string();
    let project_ev = json!({
        "project_id": "p1",
        "projection": "integration",
        "projections": ["integration", "tickets"]
    })
    .to_string();
    let parsed: serde_json::Value =
        serde_json::from_str(&decode_change(&project_ev, &scope).unwrap()).unwrap();
    assert_eq!(parsed["projection"], "integration");
    assert_eq!(parsed["projections"], json!(["integration", "tickets"]));

    let install_ev = json!({"project_id": "", "projection": "integration"}).to_string();
    let parsed_install: serde_json::Value =
        serde_json::from_str(&decode_change(&install_ev, &scope).unwrap()).unwrap();
    assert_eq!(parsed_install["project_id"], "");
    assert_eq!(parsed_install["projection"], "integration");

    let bad_install = json!({"project_id": "", "projection": "tickets"}).to_string();
    assert!(decode_change(&bad_install, &scope).is_err());
    let foreign = json!({"project_id": "p2", "projection": "integration"}).to_string();
    assert!(decode_change(&foreign, &scope).is_err());
}
