use crate::{
    assembly::{Assembly, binding, json_response, response_json, send, sign},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_domain::{identity::encode_secret, media_authoring::canonical_query_filter};
use reqwest::{RequestBuilder, StatusCode, header};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

const SWITCH: &str = include_str!("../../fixtures/3A0/rule-switch.json");

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled policy routes"
)]
async fn signed_switch_preserves_current_and_historical_custom_policy() {
    let server = Assembly::start().await;
    server.db.store.prepare_event_window().await.unwrap();
    let custom = json!({
        "routing_preset":"shared", "allowed_providers":["claude"],
        "roles":{"reviewer":{"providers":["claude"],"preferred_provider":"claude",
            "preferred_models":["sonnet"]}},
        "required_gates":["review","security"],
        "review_batch_policy":"hold_passing_for_batch",
        "review_requirements":{"security":{"independent":true}}
    });
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_build_object('policy',$2::jsonb) WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(&custom)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let owner = &server.db.owner;
    let caps = ["settings_read"];
    let (key, machine) = server.machine(&caps).await;
    let reader = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "custom-policy-reader", &caps),
        )
        .await;
    let settings = format!("/v1/projects/{PROJECT}/settings");
    let policy = format!("/v1/projects/{PROJECT}/policy");
    let (_, initial) = json_response(server.get(&settings, &reader), StatusCode::OK).await;
    let mut settings_revision = initial["data"]["revision"].as_i64().unwrap();
    let mut observed = None;
    for switch in ["allowed", "owner_only"] {
        let method = "project_settings_save";
        let args =
            json!({"expected_revision":settings_revision,"policy":{"agent_rule_changes":switch}});
        let admission = server.mint(owner).await;
        let headers = server
            .owner_headers(method, Some(PROJECT), &args, &admission)
            .await;
        let (_, saved) = json_response(
            sign(
                server.command(method, Some(PROJECT), &args, owner, &admission),
                owner,
                &headers,
                &server.db.owner_key,
            ),
            StatusCode::OK,
        )
        .await;
        settings_revision = saved["data"]["revision"].as_i64().unwrap();
        let version = saved["data"]["policy_revision"].as_i64().unwrap();
        let (_, now) = json_response(
            server.get(&format!("{policy}?revision={version}"), owner),
            StatusCode::OK,
        )
        .await;
        let mut expected = custom.clone();
        expected["agent_rule_changes"] = json!(switch);
        assert_eq!(now["data"]["policy"], expected);
        if let Some((prior, snapshot)) = observed {
            let (_, historical) = json_response(
                server.get(&format!("{policy}?revision={prior}"), owner),
                StatusCode::OK,
            )
            .await;
            assert_eq!(historical["data"], snapshot);
        }
        observed = Some((version, now["data"].clone()));
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled project and command routes"
)]
async fn owner_switch_current_proof_etag_and_exact_receipt() {
    let server = Assembly::start().await;
    server.db.store.prepare_event_window().await.unwrap();
    const METHOD: &str = "project_settings_save";
    let caps = ["settings_read", "settings_write"];
    let (key, machine) = server.machine(&caps).await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "rule-switch-reader", &caps),
        )
        .await;
    let (foreign_key, foreign_machine) = server
        .approve_machine("3i-foreign-machine", Some(OTHER_PROJECT), &caps)
        .await;
    let mut foreign_binding = binding("worker", "foreign-rule-switch-reader", &caps);
    foreign_binding.workspace_id = format!("workspace-{OTHER_PROJECT}");
    let foreign_worker = server
        .enroll(&foreign_machine, &foreign_key, &foreign_binding)
        .await;
    let owner = &server.db.owner;
    let path = format!("/v1/projects/{PROJECT}/settings");
    let foreign = format!("/v1/projects/{OTHER_PROJECT}/settings");
    let switch: Value = serde_json::from_str(SWITCH).unwrap();
    let protected = switch["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == "owner_restores_agent_rule_changes")
        .unwrap()["parameters"]["policy"]
        .clone();
    let (head, baseline) = json_response(server.get(&path, &worker), StatusCode::OK).await;
    let etag = head[header::ETAG].clone();
    let revision = baseline["data"]["revision"]
        .as_i64()
        .expect("concrete baseline revision");
    assert_eq!(
        baseline["data"]["policy"]["agent_rule_changes"],
        "owner_only"
    );
    let (foreign_tag, foreign_data) = json_response(
        server
            .get(&foreign, &foreign_worker)
            .header(header::IF_NONE_MATCH, &etag),
        StatusCode::OK,
    )
    .await;
    assert_eq!(foreign_data["data"]["revision"], revision);
    assert_ne!(foreign_tag[header::ETAG], etag);
    let own_reuse = send(
        server
            .get(&path, &worker)
            .header(header::IF_NONE_MATCH, &etag),
    )
    .await;
    assert_eq!(own_reuse.status(), StatusCode::NOT_MODIFIED);
    let denied = send(
        server
            .get(&foreign, &worker)
            .header(header::IF_NONE_MATCH, &etag),
    )
    .await;
    assert!(matches!(
        denied.status(),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));

    let args = json!({"expected_revision":revision,"policy":protected});
    let worker_admission = server.mint(&worker).await;
    let last = visible_event_count(&server).await;
    let refusal =
        send(server.command(METHOD, Some(PROJECT), &args, &worker, &worker_admission)).await;
    assert_eq!(refusal.status(), StatusCode::FORBIDDEN);
    assert_eq!(visible_event_count(&server).await, last);
    let future = server.mint(owner).await;
    let stale = server.mint(owner).await;
    let proof = server
        .owner_headers(METHOD, Some(PROJECT), &args, &future)
        .await;
    let wrong_proof = crate::assembly::Admission {
        id: future.id,
        proof: stale.proof,
    };
    let denied = send(sign(
        server.command(METHOD, Some(PROJECT), &args, owner, &wrong_proof),
        owner,
        &proof,
        &server.db.owner_key,
    ))
    .await;
    let (_, denied) = response_json(denied, StatusCode::CONFLICT).await;
    assert_eq!(denied["error"]["code"], "COMMAND_ADMISSION_REQUIRED");
    assert_eq!(denied["command_outcome"], "unknown");
    assert_eq!(visible_event_count(&server).await, last);
    let unavailable_proof = server
        .request(reqwest::Method::POST, "/v1/commands/project_settings_save")
        .bearer_auth(&owner.access_token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            json!({
                "project_id":PROJECT, "command_id":future.id,
                "expected_revision":revision, "policy":args["policy"],
            })
            .to_string(),
        );
    let (_, denied) = json_response(
        sign(unavailable_proof, owner, &proof, &server.db.owner_key),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(denied["error"]["code"], "COMMAND_ADMISSION_REQUIRED");
    let contaminated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.commands WHERE command_id=$1)
            OR EXISTS(SELECT FROM checklist.operations WHERE command_id=$1)
            OR EXISTS(SELECT FROM checklist.legacy_command_ids WHERE command_id=$1::text::uuid)",
    )
    .bind(future.id.to_string())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert!(
        !contaminated,
        "a refused unproved ID must not reserve or dispatch"
    );

    let call = || {
        sign(
            server.command(METHOD, Some(PROJECT), &args, owner, &future),
            owner,
            &proof,
            &server.db.owner_key,
        )
    };
    // Open the real response and drop its body. The status/replay path must
    // reconcile the original admission, even when the caller lost the body.
    let lost = send(call()).await;
    assert_eq!(lost.status(), StatusCode::OK);
    drop(lost);
    let receipt_path = format!("/v1/commands/{}", future.id);
    let (_, receipt) = json_response(server.get(&receipt_path, owner), StatusCode::OK).await;
    let (_, replay) = json_response(call(), StatusCode::OK).await;
    assert_eq!(replay["command_id"], future.id.to_string());
    assert_eq!(replay["data"]["revision"], revision + 1);
    assert_eq!(replay["data"]["policy"]["agent_rule_changes"], "allowed");
    assert_eq!(receipt["command_id"], replay["command_id"]);
    assert_eq!(receipt["data"], replay["data"]);
    let (updated_headers, updated) = json_response(
        server
            .get(&path, &worker)
            .header(header::IF_NONE_MATCH, &etag),
        StatusCode::OK,
    )
    .await;
    assert_ne!(updated_headers[header::ETAG], etag);
    assert_eq!(updated["data"]["policy"]["agent_rule_changes"], "allowed");
    assert_eq!(visible_event_count(&server).await - last, 2);
    if let Some(swift) = crate::assembly::reference::paired("2D") {
        for (observed, step) in [
            (&baseline["data"], "disabled_readback"),
            (&replay["data"], "owner_restores"),
            (&updated["data"], "restored_readback"),
        ] {
            let expected = swift.get(step).expect("Swift settings step");
            assert_eq!(
                observed["policy"]["agent_rule_changes"],
                expected["agent_rule_changes"]
            );
            for field in ["revision", "settings_revision", "policy_revision"] {
                let swift_start = swift["disabled_readback"][field].as_i64().unwrap();
                let rust_start = baseline["data"][field].as_i64().unwrap();
                assert_eq!(
                    observed[field].as_i64().unwrap() - rust_start,
                    expected[field].as_i64().unwrap() - swift_start,
                    "{step}/{field}"
                );
            }
        }
        let events: Vec<String> = sqlx::query_scalar(
            "SELECT kind FROM checklist.events WHERE project_id=$1 ORDER BY seq",
        )
        .bind(PROJECT)
        .fetch_all(&server.db.pool)
        .await
        .unwrap();
        let expected: Vec<_> = swift["owner_restores"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(&events[usize::try_from(last).unwrap()..], expected);
    }
}

async fn visible_event_count(server: &Assembly) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM checklist.events WHERE project_id=$1")
        .bind(PROJECT)
        .fetch_one(&server.db.pool)
        .await
        .expect("count fixture project events")
}

macro_rules! paired_project_case {
    ($test:ident, $fixture:literal) => {
        #[tokio::test]
        #[cfg_attr(
            not(feature = "assembled-3i"),
            ignore = "requires assembled project and ticket routes"
        )]
        async fn $test() {
            let server = Assembly::start().await;
            run(
                &server,
                $fixture,
                include_str!(concat!("../../fixtures/3A/", $fixture, ".json")),
            )
            .await;
        }
    };
}

paired_project_case!(ready_queue_and_required_prerequisites, "queue-ready");
paired_project_case!(
    status_remap_reconciles_ticket_and_taxonomy,
    "taxonomy-remap"
);
paired_project_case!(bulk_undo_respects_edited_member_and_replays, "bulk-undo");
paired_project_case!(
    real_overview_search_and_ordered_request_projection,
    "search-overview"
);
paired_project_case!(localized_ticket_counts_remain_distinct, "localized-counts");
paired_project_case!(
    active_ticket_facets_match_the_selected_surface,
    "active-facets"
);
paired_project_case!(
    epic_delete_refuses_retained_and_foreign_references,
    "epic-proof"
);
paired_project_case!(
    epic_delete_refuses_oversized_history_proof,
    "epic-oversized"
);

paired_project_case!(
    epic_delete_rechecks_an_incoming_reference_after_the_writer_commits,
    "epic-concurrent-reference"
);

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled ticket routes with the Mac filter wire format"
)]
async fn ticket_filters_keep_a_literal_plus_on_both_routes() {
    let server = Assembly::start().await;
    super::work::seed_project(&server).await;
    let matching = super::work::queued_ticket(&server, "Literal C++ text").await;
    super::work::queued_ticket(&server, "Literal C text").await;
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

        for malformed in [
            format!("{path}?filter={filter}%3D"),
            format!("{path}?filter={filter}&filter={filter}"),
            format!("{path}?filter={}", encode_secret(br#"{"view": {}}"#)),
            format!("{path}?filter={}", encode_secret(br#"{"foreign":{}}"#)),
        ] {
            let reply = send(server.get(&malformed, owner)).await;
            assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        }
        let both = send(server.get_query(
            &path,
            owner,
            &[("filter", filter), ("view", view.to_string())],
        ))
        .await;
        assert_eq!(both.status(), StatusCode::BAD_REQUEST);
    }
}

fn wire_filter(view: &Value) -> String {
    encode_secret(&canonical_query_filter(&json!({"view":view})).expect("canonical ticket filter"))
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled Epic query"
)]
async fn epic_selector_returns_the_exact_epic_within_the_project() {
    let server = Assembly::start().await;
    super::work::seed_project(&server).await;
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
        StatusCode::OK,
    )
    .await;
    assert_eq!(foreign["data"]["groups"], json!([]));
    let ambiguous =
        send(server.get_query(&path, owner, &[("epic_id", "epic"), ("key", "ID-E1")])).await;
    assert_eq!(ambiguous.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled owner reads"
)]
async fn global_owner_reads_and_cursors_follow_current_project_grants() {
    let server = Assembly::start().await;
    super::work::seed_project(&server).await;
    super::work::queued_ticket(&server, "Home ticket one").await;
    super::work::queued_ticket(&server, "Home ticket two").await;
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'foreign-epic','FX-E1',1,'Foreign Epic')",
    )
    .bind(OTHER_PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'queued',1,'Queued','queued',1)",
    )
    .bind(OTHER_PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,readiness,kind,assigned_owner)
        VALUES($1,'foreign-owner-ticket','FX-1',1,'foreign-epic','queued','Foreign owner ticket','ready','question',true)")
        .bind(OTHER_PROJECT).execute(&server.db.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.human_requests
        (id,project_id,task_id,revision,requester_kind,requester_label,form_revision,blocking,state,created_at,form)
        VALUES('foreign-owner-request',$1,'foreign-owner-ticket',1,'system','fixture',1,false,'pending',statement_timestamp(),'{}')")
        .bind(OTHER_PROJECT).execute(&server.db.pool).await.unwrap();

    let owner = &server.db.owner;
    let filter = wire_filter(
        &json!({"surface":"tickets","status_filter":"all","tag_filter":"all",
                                     "group_by":"none","order_by":"manual"}),
    );
    let global = "/v1/tickets";
    let (projects_headers, _) =
        json_response(server.get("/v1/projects", owner), StatusCode::OK).await;
    let (_, before) = json_response(
        server.get_query(
            global,
            owner,
            &[("filter", filter.as_str()), ("limit", "1")],
        ),
        StatusCode::OK,
    )
    .await;
    let before = &before["data"]["tickets_page"];
    assert_eq!(before["matched_count"], 3);
    assert_eq!(before["human_task_count"], 1);
    assert_eq!(before["outstanding_request_count"], 2);
    let old_cursor = before["next_cursor"].as_str().unwrap();

    let scoped = format!("/v1/projects/{PROJECT}/tickets");
    let (_, page) = json_response(
        server.get_query(&scoped, owner, &[("filter", filter.as_str())]),
        StatusCode::OK,
    )
    .await;
    let scoped_page = &page["data"]["tickets_page"];
    assert_eq!(scoped_page["projects"].as_array().unwrap().len(), 1);
    assert_eq!(scoped_page["outstanding_request_count"], 1);
    assert_eq!(scoped_page["human_task_count"], 0);

    server.revoke(owner, Some(OTHER_PROJECT)).await;
    let (headers, listed) = json_response(
        server
            .get("/v1/projects", owner)
            .header(header::IF_NONE_MATCH, &projects_headers[header::ETAG]),
        StatusCode::OK,
    )
    .await;
    assert_ne!(headers[header::ETAG], projects_headers[header::ETAG]);
    let ids = listed["data"]["projects"].as_array().unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0]["id"], PROJECT);
    let (_, after) = json_response(
        server.get_query(global, owner, &[("filter", filter.as_str())]),
        StatusCode::OK,
    )
    .await;
    let after = &after["data"]["tickets_page"];
    assert_eq!(after["matched_count"], 2);
    assert_eq!(after["human_task_count"], 0);
    assert_eq!(after["outstanding_request_count"], 1);
    assert_eq!(after["projects"], scoped_page["projects"]);
    let (_, reset) = json_response(
        server.get_query(
            global,
            owner,
            &[
                ("filter", filter.as_str()),
                ("limit", "1"),
                ("cursor", old_cursor),
            ],
        ),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(reset["error"]["code"], "CURSOR_RESET");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled project responses"
)]
async fn cursor_pages_never_reuse_conditional_responses() {
    let server = Assembly::start().await;
    super::work::seed_project(&server).await;
    super::work::queued_ticket(&server, "First").await;
    super::work::queued_ticket(&server, "Second").await;
    let owner = &server.db.owner;
    let path = format!("/v1/projects/{PROJECT}/tickets?limit=1");
    let (headers, page) = json_response(server.get(&path, owner), StatusCode::OK).await;
    assert!(page["data"]["next_cursor"].is_string());
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert!(!headers.contains_key(header::ETAG));
    let (headers, _) = json_response(
        server.get(&path, owner).header(header::IF_NONE_MATCH, "*"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");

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

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled ticket search"
)]
async fn ticket_note_search_bounds_aggregation_and_preserves_note_order() {
    let server = Assembly::start().await;
    super::work::seed_project(&server).await;
    let ticket = super::work::queued_ticket(&server, "Bounded transcript").await;
    let seed = |count: i64, prefix: &'static str| {
        let ticket = &ticket;
        let pool = &server.db.pool;
        async move {
            // Keep the fixture insert below the PostgreSQL gate's transaction budget.
            for first in (1..=count).step_by(500) {
                let last = (first + 499).min(count);
                sqlx::query("INSERT INTO checklist.messages
                (id,project_id,task_id,revision,author,author_kind,origin,kind,effective_audience,body,created_at)
                SELECT $3||ordinal,$1,$2,1,'synthetic','system','system','note','all',
                    CASE ordinal WHEN 1 THEN 'boundary' WHEN 2 THEN 'phrase' ELSE 'tail' END,
                    statement_timestamp() FROM generate_series($4::bigint,$5::bigint) ordinal ORDER BY ordinal")
                    .bind(PROJECT).bind(ticket).bind(prefix).bind(first).bind(last).execute(pool).await.unwrap();
            }
        }
    };
    seed(10_000, "note-").await;
    let filter = wire_filter(
        &json!({"surface":"tickets","status_filter":"all","tag_filter":"all",
                                  "group_by":"none","order_by":"manual"}),
    );
    let path = format!("/v1/projects/{PROJECT}/tickets?filter={filter}&text=boundary%20phrase");
    let owner = &server.db.owner;
    let (_, matched) = json_response(server.get(&path, owner), StatusCode::OK).await;
    assert_eq!(matched["data"]["tickets_page"]["matched_count"], 1);
    assert_eq!(matched["data"]["tickets_page"]["tasks"][0]["id"], ticket);

    seed(1, "over-count-").await;
    let (_, refusal) = json_response(server.get(&path, owner), StatusCode::PAYLOAD_TOO_LARGE).await;
    assert_eq!(refusal["error"]["code"], "RESULT_TOO_LARGE");

    // Select a different ticket to exercise the byte limit below the row limit.
    let large = super::work::queued_ticket(&server, "Large notes").await;
    sqlx::query("INSERT INTO checklist.messages
        (id,project_id,task_id,revision,author,author_kind,origin,kind,effective_audience,body,created_at)
        SELECT 'large-'||ordinal,$1,$2,1,'synthetic','system','system','note','all',
               repeat('a',65536),statement_timestamp() FROM generate_series(1,256) ordinal")
        .bind(PROJECT).bind(&large).execute(&server.db.pool).await.unwrap();
    let keys = json!([large]).to_string();
    let (_, refusal) = json_response(
        server.get_query(
            &format!("/v1/projects/{PROJECT}/tickets"),
            owner,
            &[
                ("filter", filter.as_str()),
                ("text", "boundary phrase"),
                ("keys", keys.as_str()),
            ],
        ),
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await;
    assert_eq!(refusal["error"]["code"], "RESULT_TOO_LARGE");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled bulk commands and a materialized receipt"
)]
async fn full_bulk_undo_replays_the_offloaded_receipt() {
    let swift = crate::assembly::reference::paired("scale-history");
    for (brief_bytes, include_snapshots) in [(512, true), (5_500, false)] {
        check_full_bulk_undo(brief_bytes, include_snapshots, swift.as_ref()).await;
    }
}

async fn check_full_bulk_undo(brief_bytes: i32, include_snapshots: bool, swift: Option<&Value>) {
    let server = Assembly::start().await;
    super::work::seed_project(&server).await;
    let owner = &server.db.owner;
    let created = server
        .owner_command(
            "tag_create",
            Some(PROJECT),
            &json!({"name":"Synthetic batch marker"}),
        )
        .await;
    let (_, tag) = response_json(created, StatusCode::OK).await;
    let tag = tag["data"]["id"].as_str().unwrap();
    let ids: Vec<String> = sqlx::query_scalar(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,readiness,kind,priority)
         SELECT $1,id,id,1,'epic','queued','Bulk member',repeat('x',$2),'ready','question','normal'
         FROM generate_series(1,200) AS n CROSS JOIN LATERAL (SELECT 'bulk-' || n::text AS id) AS numbered
         RETURNING id::text",
    )
    .bind(PROJECT)
    .bind(brief_bytes)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    let tasks = |revision| {
        ids.iter()
            .map(|id| json!({"task_id":id,"expected_revision":revision}))
            .collect::<Vec<_>>()
    };
    let edit = server
        .owner_command(
            "task_bulk_edit",
            Some(PROJECT),
            &json!({
                "tasks":tasks(1),"changes":{"kind":"tags","add":[tag]},"preview":false,
            }),
        )
        .await;
    let (status, edit) = server.terminal(owner, Some(PROJECT), edit).await;
    assert_eq!(status, StatusCode::OK, "{}", edit["error"]["code"]);
    assert_eq!(edit["data"]["affected_count"], 200);
    assert_eq!(
        edit["data"]["rows"][0].get("before").is_some(),
        include_snapshots
    );
    let original = edit["command_id"].as_str().unwrap();
    let (_, observed) = json_response(
        server.get_query(
            &format!("/v1/commands/{original}"),
            owner,
            &[("project_id", PROJECT)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(observed["data"], edit["data"]);
    let saved_offline: bool = sqlx::query_scalar(
        "SELECT payload_id IS NOT NULL FROM checklist.commands WHERE command_id=$1 AND project_id=$2",
    ).bind(original).bind(PROJECT).fetch_one(&server.db.pool).await.unwrap();
    assert!(
        saved_offline,
        "the original receipt must reach the durable payload path"
    );

    let args = json!({"tasks":tasks(2),"original_command_id":original,"preview":false});
    let admission = server.mint(owner).await;
    let proof = server
        .owner_headers("task_bulk_undo", Some(PROJECT), &args, &admission)
        .await;
    let command = || {
        sign(
            server.command("task_bulk_undo", Some(PROJECT), &args, owner, &admission),
            owner,
            &proof,
            &server.db.owner_key,
        )
    };
    let (status, first) = server
        .terminal(owner, Some(PROJECT), send(command()).await)
        .await;
    assert_eq!(status, StatusCode::OK, "{}", first["error"]["code"]);
    assert_eq!(first["data"]["affected_count"], 200);
    let (status, replay) = server
        .terminal(owner, Some(PROJECT), send(command()).await)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first, replay);
    let undone: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2)
           AND revision=3 AND NOT EXISTS (SELECT FROM checklist.ticket_tags tt
               WHERE tt.project_id=checklist.tickets.project_id AND tt.ticket_id=checklist.tickets.id)",
    ).bind(PROJECT).bind(&ids).fetch_one(&server.db.pool).await.unwrap();
    assert_eq!(undone, 200);
    if let Some(swift) = swift {
        assert_eq!(edit["data"]["affected_count"], swift["bulk-200"][1]);
        assert_eq!(json!(undone), swift["undo-200"][1]);
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled status remap and operation receipts across audit pages"
)]
async fn large_status_remap_matches_every_ticket_revision_and_publishes_ordered_audit() {
    const CASE: &str = include_str!("../../fixtures/3A/taxonomy-remap.json");
    let swift = crate::assembly::reference::paired("scale-history");
    let paired: Value = serde_json::from_str(CASE).unwrap();
    let step = |id| {
        paired
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap()
    };
    for count in [199_i64, 200, 1500] {
        let server = Assembly::start().await;
        super::work::seed_project(&server).await;
        let owner = &server.db.owner;
        let create = server
            .owner_command(
                "status_create",
                Some(PROJECT),
                &json!({
                    "name":step("make-queued")["parameters"]["name"],"category":"queued",
                }),
            )
            .await;
        let (status, target) = server.terminal(owner, Some(PROJECT), create).await;
        assert_eq!(status, StatusCode::OK);
        let target = target["data"]["id"].as_str().unwrap();
        sqlx::query(
            "INSERT INTO checklist.tickets
            (project_id,id,key,revision,epic_id,status_id,title,readiness,kind)
            SELECT $1,id,id,1,'epic','queued','Synthetic remap member','ready','question'
            FROM generate_series(1,$2::bigint) AS n
            CROSS JOIN LATERAL (SELECT 'remap-' || lpad(n::text,4,'0') AS id) AS numbered",
        )
        .bind(PROJECT)
        .bind(count)
        .execute(&server.db.pool)
        .await
        .unwrap();
        let tasks: Vec<String> = (1..=count).map(|n| format!("remap-{n:04}")).collect();
        let revisions: Map<_, _> = tasks.iter().map(|id| (id.clone(), json!(1))).collect();
        let mut args = json!({"status_id":"queued","expected_revision":1,"remap_target_status_id":target,
            "expected_task_revisions":revisions});
        let head: i64 = sqlx::query_scalar("SELECT event_head FROM checklist.installation")
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
        if count == 1500 {
            let last = tasks.last().unwrap();
            args["expected_task_revisions"]
                .as_object_mut()
                .unwrap()
                .remove(last);
            let omitted = server
                .owner_command("status_retire", Some(PROJECT), &args)
                .await;
            let (status, failure) = server.terminal(owner, Some(PROJECT), omitted).await;
            assert!(!status.is_success());
            assert_eq!(failure["error"]["code"], step("remap-conflict")["code"]);
            args["expected_task_revisions"][last] = json!(2);
            let stale = server
                .owner_command("status_retire", Some(PROJECT), &args)
                .await;
            let (status, failure) = server.terminal(owner, Some(PROJECT), stale).await;
            assert!(!status.is_success());
            assert_eq!(failure["error"]["code"], step("remap-conflict")["code"]);
            let untouched: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND status_id='queued' AND revision=1")
                .bind(PROJECT).fetch_one(&server.db.pool).await.unwrap();
            assert_eq!(untouched, count);
            args["expected_task_revisions"][last] = json!(1);
        }
        let accepted = server
            .owner_command("status_retire", Some(PROJECT), &args)
            .await;
        let (status, receipt) = server.terminal(owner, Some(PROJECT), accepted).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(receipt["data"]["retired"], step("remap")["expect"][0]);
        if let Some(swift) = &swift {
            assert_eq!(receipt["data"]["retired"], swift["remap-1500"][0]);
            assert_eq!(receipt["data"]["revision"], swift["remap-1500"][1]);
        }
        if count == 199 {
            let mut writer = server.db.pool.begin().await.unwrap();
            let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *writer)
                .await
                .unwrap();
            sqlx::query(
                "SELECT command_id FROM checklist.commands WHERE project_id=$1 AND command_id=$2 FOR UPDATE",
            )
            .bind(PROJECT)
            .bind(receipt["command_id"].as_str().unwrap())
            .execute(&mut *writer)
            .await
            .unwrap();
            let operation = receipt["operation_id"].as_str().unwrap();
            let (observed, ()) = tokio::join!(
                server.wait_operation(owner, operation, Some(PROJECT), "5"),
                async {
                    tokio::time::timeout(Duration::from_secs(4), async {
                        loop {
                            let waiting: bool = sqlx::query_scalar(
                                "SELECT EXISTS (SELECT FROM pg_stat_activity
                                  WHERE datname=current_database() AND wait_event_type='Lock'
                                    AND query LIKE '%checklist.commands%FOR UPDATE%'
                                    AND $1=ANY(pg_blocking_pids(pid)))",
                            )
                            .bind(blocker)
                            .fetch_one(&server.db.pool)
                            .await
                            .unwrap();
                            if waiting {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .expect("assembled receipt reader reached the locked command row");
                    tokio::time::sleep(Duration::from_millis(650)).await;
                    writer.commit().await.unwrap();
                }
            );
            assert_eq!(observed["wait"]["finished"], true);
            assert_eq!(observed["command_id"], receipt["command_id"]);
            assert_eq!(observed["data"], receipt["data"]);
            for seconds in ["0", "0.125", "60"] {
                let replay = server
                    .wait_operation(owner, operation, Some(PROJECT), seconds)
                    .await;
                assert_eq!(replay["wait"]["finished"], true, "wait_seconds={seconds}");
                assert_eq!(replay["data"], receipt["data"]);
            }
            assert_eq!(
                server
                    .wait_operation(owner, operation, Some(PROJECT), "-1")
                    .await["error"]["code"],
                "INVALID_INPUT"
            );
        }
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT id,status_id,revision::bigint FROM checklist.tickets
             WHERE project_id=$1 ORDER BY id",
        )
        .bind(PROJECT)
        .fetch_all(&server.db.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), tasks.len());
        for ((id, status, revision), expected) in rows.iter().zip(&tasks) {
            assert_eq!(id, expected);
            assert_eq!(status, target, "{id} retained the wrong status");
            assert_eq!(*revision, 2, "{id} has the wrong ticket revision");
        }
        let history: Vec<(i64, String, i64)> = sqlx::query_as(
            "SELECT seq,entity_id::text,entity_revision::bigint FROM checklist.events WHERE project_id=$1
             AND seq>$2 AND kind='status_remapped' ORDER BY seq",
        )
        .bind(PROJECT)
        .bind(head)
        .fetch_all(&server.db.pool)
        .await
        .unwrap();
        assert_eq!(history.len(), tasks.len());
        if count == 1500
            && let Some(swift) = &swift
        {
            let observed = swift["remap-history"][0]
                .as_array()
                .expect("Swift remap audit");
            let remaps: Vec<_> = observed
                .iter()
                .filter(|row| row[0] == "status_remapped")
                .collect();
            assert_eq!(remaps.len(), history.len());
            assert!(remaps.iter().all(|row| row[3] == true && row[4] == true));
        }
        for (offset, ((seq, changed, revision), expected)) in history.iter().zip(tasks).enumerate()
        {
            assert_eq!(*seq, head + i64::try_from(offset).unwrap() + 1);
            assert_eq!(changed, &expected);
            assert_eq!(*revision, 2, "{changed} has the wrong audit revision");
        }
        let final_head: i64 = sqlx::query_scalar("SELECT event_head FROM checklist.installation")
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
        assert_eq!(final_head, head + count + 1);
    }
}

async fn run(server: &Assembly, name: &str, fixture: &str) {
    let started = std::time::Instant::now();
    server
        .db
        .store
        .prepare_event_window()
        .await
        .expect("prepare fixture event window");
    let mut transcript = Map::new();
    let steps: Vec<Value> = serde_json::from_str(fixture).expect("existing paired 3A fixture");
    let mut bindings = BTreeMap::new();
    for step in steps {
        let id = step["id"].as_str().unwrap();
        let method = step["method"].as_str().unwrap();
        let mut args = expand(&step["parameters"], &bindings);
        let project = args.as_object_mut().unwrap().remove("project_id");
        let project = project.as_ref().and_then(Value::as_str);
        let (status, value) = if method.starts_with("fixture_") {
            let data = seed_observation(server, method, project, &args).await;
            (StatusCode::OK, json!({"data":data}))
        } else {
            let reply = if let Some(read) = project_read(server, method, project, &args) {
                send(read).await
            } else {
                server.owner_command(method, project, &args).await
            };
            let status = reply.status();
            let location = reply.headers().get(header::LOCATION).cloned();
            let body = crate::assembly::response_bytes(reply).await;
            let value: Value = serde_json::from_slice(&body)
                .unwrap_or_else(|_| panic!("{id} returned non-JSON HTTP {status} for {method}"));
            if status == StatusCode::ACCEPTED {
                let operation = value["operation_id"]
                    .as_str()
                    .expect("original operation ID");
                assert_eq!(
                    location.unwrap().to_str().unwrap(),
                    format!("/v1/operations/{operation}")
                );
                let terminal = server
                    .wait_operation(&server.db.owner, operation, project, "20")
                    .await;
                assert_ne!(
                    terminal["wait"]["finished"], false,
                    "{id} operation timed out"
                );
                let outcome = if terminal["error"].is_null() {
                    StatusCode::OK
                } else {
                    StatusCode::CONFLICT
                };
                (outcome, terminal)
            } else {
                (status, value)
            }
        };
        if let Some(code) = step["code"].as_str() {
            assert!(!status.is_success(), "{id} incorrectly succeeded");
            assert_eq!(value["error"]["code"], code, "{id}");
            let mut failure = json!({"code":value["error"]["code"]});
            if let Some(details) = step.get("details") {
                assert_eq!(
                    value["error"].get("details"),
                    Some(&expand(details, &bindings)),
                    "{id}"
                );
                failure["details"] = details.clone();
            }
            transcript.insert(id.to_owned(), failure);
            continue;
        }
        assert_eq!(status, StatusCode::OK, "{id} ({method})");
        assert!(value["error"].is_null(), "{id}");
        let mut data = value["data"].clone();
        if let Some(command) = value["command_id"].as_str() {
            data["command_id"] = json!(command);
        }
        if let Some(definitions) = step["bind"].as_object() {
            for (name, path) in definitions {
                let selected = required_field(&data, path, id);
                assert!(!selected.is_null(), "{id} null fixture binding {name}");
                assert!(
                    bindings.insert(name.clone(), selected).is_none(),
                    "{id} duplicated binding {name}"
                );
            }
        }
        if let Some(compare) = step["compare"].as_array() {
            let values = compare
                .iter()
                .map(|path| required_field(&data, path, id))
                .collect();
            transcript.insert(id.to_owned(), Value::Array(values));
        }
        if let Some(observe) = step["observe"].as_array() {
            let expected = expand(&step["expect"], &bindings);
            assert_eq!(Some(observe.len()), expected.as_array().map(Vec::len));
            for (index, path) in observe.iter().enumerate() {
                let path = path.as_str().expect("fixture JSON path");
                assert_eq!(
                    select(&data, path).as_ref(),
                    Some(&expected[index]),
                    "{id} diverges at {path}"
                );
            }
            // Equality above proves these declared symbolic values match.
            transcript.insert(id.to_owned(), step["expect"].clone());
        }
        if let Some(paths) = step["absent"].as_array() {
            for path in paths {
                let path = path.as_str().expect("literal fixture JSON pointer");
                assert!(!path.split('/').any(|field| field == "*"));
                assert!(
                    data.pointer(path).is_none(),
                    "{id} expected {path} to be absent"
                );
            }
        }
    }
    if let Some(reference) = crate::assembly::reference::paired(name) {
        let paired = reference
            .as_object()
            .expect("registered paired Swift scenario");
        for (step, expected) in paired {
            assert_eq!(
                transcript.get(step),
                Some(expected),
                "{name}/{step}: first differing Swift step"
            );
        }
        assert_eq!(transcript.len(), paired.len(), "{name} step count");
    }
    println!(
        "3I/3A {name}, fixture SHA-256 {}, Rust {:?}",
        checklist_domain::project_transfer::sha256(fixture.as_bytes()),
        started.elapsed()
    );
}

fn project_read(
    server: &Assembly,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Option<RequestBuilder> {
    let scoped = || format!("/v1/projects/{}", project.expect("fixture project scope"));
    let mut filter = args.as_object().unwrap().clone();
    let path = match method {
        "task_list" if project.is_none() => "/v1/tickets".to_owned(),
        "task_list" => format!("{}/tickets", scoped()),
        "task_get" => {
            let task = filter
                .remove("task_id")
                .or_else(|| filter.remove("key"))
                .unwrap();
            format!("{}/tickets/{}", scoped(), task.as_str().unwrap())
        }
        "relation_list" => match filter.remove("task_id").or_else(|| filter.remove("key")) {
            Some(task) => format!("{}/tickets/{}/relations", scoped(), task.as_str().unwrap()),
            None => format!("{}/relations", scoped()),
        },
        "taxonomy_get" => format!("{}/taxonomy", scoped()),
        "epic_list" => format!("{}/epics", scoped()),
        "policy_get" => format!("{}/policy", scoped()),
        "project_list" => "/v1/projects".into(),
        _ => return None,
    };
    if method == "task_list"
        && let Some(view) = filter.remove("view")
    {
        filter.insert("filter".into(), json!(wire_filter(&view)));
    }
    let fields: Vec<_> = filter
        .into_iter()
        .map(|(key, value)| {
            let text = match value {
                Value::String(text) => text,
                value => value.to_string(),
            };
            (key, text)
        })
        .collect();
    let request = server.get_query(&path, &server.db.owner, &fields);
    if method == "task_list" {
        // Match the Mac client's URLComponents encoding for ticket searches.
        let encoded = request.build().expect("encode ticket query fields");
        if let Some(query) = encoded.url().query() {
            return Some(server.get(
                &format!("{path}?{}", query.replace('+', "%20")),
                &server.db.owner,
            ));
        }
        return Some(server.get(&path, &server.db.owner));
    }
    Some(request)
}

// Fixtures name historical inputs rather than copying whole stores. The
// assembled route still supplies every result and cursor being compared.
async fn seed_observation(
    server: &Assembly,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Value {
    let pool = &server.db.pool;
    match method {
        "fixture_activate" => {
            let changed = sqlx::query(
                "UPDATE checklist.tickets SET status_id=(
                    SELECT id FROM checklist.statuses WHERE project_id=$1 AND category='active'
                 ) WHERE project_id=$1 AND id=$2",
            )
            .bind(project)
            .bind(args["task_id"].as_str())
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(changed.rows_affected(), 1);
        }
        "fixture_triage" => {
            let id = Uuid::new_v4().to_string();
            let mut tx = pool.begin().await.unwrap();
            let (prefix, number): (String, i64) = sqlx::query_as(
                "UPDATE checklist.projects SET next_triage_number=next_triage_number+1
                 WHERE id=$1 RETURNING key_prefix,next_triage_number-1",
            )
            .bind(project)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            let tasks = args["task_ids"].as_array().unwrap();
            sqlx::query(
                "INSERT INTO checklist.triages(project_id,id,key,revision,name,details)
                 VALUES($1,$2,$3,$4,$5,$6)",
            )
            .bind(project)
            .bind(&id)
            .bind(format!("{prefix}-T{number}"))
            .bind(tasks.len() as i64 + 1)
            .bind(args["name"].as_str())
            .bind(json!({"purpose":args["purpose"]}))
            .execute(&mut *tx)
            .await
            .unwrap();
            for task in tasks {
                sqlx::query(
                    "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
                     VALUES($1,$2,1,$3,$4,statement_timestamp())",
                )
                .bind(project)
                .bind(Uuid::new_v4().to_string())
                .bind(&id)
                .bind(task.as_str())
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();
            return json!({"id":id});
        }
        "fixture_order" => {
            let tickets: Vec<&str> = args["task_ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|task| task.as_str().unwrap())
                .collect();
            let changed = sqlx::query(
                "UPDATE checklist.tickets t SET sort_order=o.ordinal-1
                 FROM unnest($2::text[]) WITH ORDINALITY AS o(task_id,ordinal)
                 WHERE t.project_id=$1 AND t.id=o.task_id",
            )
            .bind(project)
            .bind(&tickets)
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(changed.rows_affected(), tickets.len() as u64);
        }
        "fixture_record" if args["family"] == "message" => {
            let mut body = args["body"].as_str().unwrap_or_default().to_owned();
            if let Some(extra) = args["body_size"].as_u64() {
                body.push_str(&"x".repeat(usize::try_from(extra).unwrap()));
            }
            sqlx::query(
                "INSERT INTO checklist.messages
                  (id,project_id,task_id,revision,author,author_kind,origin,kind,effective_audience,body,created_at)
                 VALUES($1,$2,$3,1,'synthetic','system','system','note','all',$4,statement_timestamp())",
            ).bind(Uuid::new_v4().to_string()).bind(project).bind(args["task_id"].as_str())
            .bind(body).execute(pool).await.unwrap();
        }
        "fixture_record" if args["family"] == "note_ref" => {
            let target = args["target"].as_str().unwrap();
            let reference = if args["nested_key"] == true {
                json!({(target):true})
            } else {
                json!({"value":target})
            };
            sqlx::query(
                "INSERT INTO checklist.workflow_records(id,project_id,revision,family,details)
                 VALUES($1,$2,1,'fixture_note_ref',$3)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(project)
            .bind(json!({"nested":reference}))
            .execute(pool)
            .await
            .unwrap();
        }
        "fixture_epic_revision" => {
            let changed =
                sqlx::query("UPDATE checklist.epics SET revision=$3 WHERE project_id=$1 AND id=$2")
                    .bind(project)
                    .bind(args["epic_id"].as_str())
                    .bind(args["revision"].as_i64())
                    .execute(pool)
                    .await
                    .unwrap();
            assert_eq!(changed.rows_affected(), 1);
        }
        "fixture_event" => {
            server.db.store.prepare_event_window().await.unwrap();
            sqlx::query(
                "WITH clock AS (
                   UPDATE checklist.installation SET event_head=event_head+1
                   RETURNING event_head
                 ), journal AS (
                   INSERT INTO checklist.event_ids(id,seq,occurred_at)
                   SELECT $1,event_head,statement_timestamp() FROM clock
                   RETURNING id,seq,occurred_at
                 )
                 INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,visibility,payload)
                 SELECT id,seq,occurred_at,$2,$3,'synthetic',$4,'project','{}'::jsonb FROM journal",
            ).bind(Uuid::new_v4().to_string()).bind(project).bind(args["entity_id"].as_str())
                .bind(args["kind"].as_str()).execute(pool).await.unwrap();
        }
        "fixture_request" => {
            sqlx::query(
                "INSERT INTO checklist.human_requests
                  (id,project_id,task_id,revision,requester_kind,requester_label,form_revision,blocking,state,created_at,form)
                 VALUES($1,$2,$3,1,'system','fixture',1,false,$4,$5::text::timestamptz,$6)",
            ).bind(args["request_id"].as_str()).bind(project).bind(args["task_id"].as_str())
            .bind(args["state"].as_str()).bind(args["created_at"].as_str())
            .bind(json!({"title":args["title"]})).execute(pool).await.unwrap();
        }
        "fixture_concurrent" => {
            let epic = args["epic_id"].as_str().expect("contended Epic");
            let mut writer = pool.begin().await.unwrap();
            sqlx::query(
                "INSERT INTO checklist.workflow_records(id,family,revision,details)
                 VALUES($1,'fixture_ref',1,$2)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(json!({"nested":{"target":epic}}))
            .execute(&mut *writer)
            .await
            .unwrap();
            let request = server
                .owner_command(
                    "epic_delete",
                    project,
                    &json!({"epic_id":epic,"expected_revision":1}),
                )
                .await;
            let (_, accepted) = response_json(request, StatusCode::ACCEPTED).await;
            let op = accepted["operation_id"].as_str().unwrap();
            let completion = server.wait_operation(&server.db.owner, op, project, "10");
            tokio::pin!(completion);
            let blocked = tokio::time::timeout(Duration::from_secs(4), async {
                while !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT FROM pg_stat_activity
                       WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'SELECT index_ready%')",
                ).fetch_one(pool).await.unwrap() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
            tokio::select! {
                result = blocked => result.expect("the deletion worker reached the held reference fence"),
                _ = &mut completion => panic!("deletion settled while its conflicting reference was uncommitted"),
            }
            writer.commit().await.unwrap();
            let result = completion.await;
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.epics WHERE project_id=$1 AND id=$2)",
            )
            .bind(project)
            .bind(epic)
            .fetch_one(pool)
            .await
            .unwrap();
            return json!({"deletion":result["error"]["code"],"still_exists":exists});
        }
        _ => panic!("fixture requires an unregistered seed step {method}"),
    }
    json!({})
}

fn expand(template: &Value, bindings: &BTreeMap<String, Value>) -> Value {
    match template {
        Value::Array(items) => {
            Value::Array(items.iter().map(|value| expand(value, bindings)).collect())
        }
        Value::Object(fields) => {
            if let Some(reference) = fields.get("$ref") {
                assert_eq!(fields.len(), 1);
                return bindings[reference.as_str().expect("fixture reference")].clone();
            }
            Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| {
                        let key = key
                            .strip_prefix("$key:")
                            .map(|key| bindings[key].as_str().unwrap().to_owned())
                            .unwrap_or_else(|| key.clone());
                        (key, expand(value, bindings))
                    })
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

fn required_field(value: &Value, path: &Value, step: &str) -> Value {
    let path = path.as_str().expect("fixture JSON pointer");
    select(value, path).unwrap_or_else(|| panic!("{step}: missing {path}"))
}

fn select(value: &Value, path: &str) -> Option<Value> {
    let wildcard = path
        .split_once("/*/")
        .map(|(prefix, _)| prefix)
        .or_else(|| path.strip_suffix("/*"));
    if let Some(prefix) = wildcard {
        let suffix = &path[prefix.len() + 2..];
        return value
            .pointer(prefix)?
            .as_array()?
            .iter()
            .map(|item| select(item, suffix))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array);
    }
    value.pointer(path).cloned()
}

#[test]
fn paired_project_fixture_expands_only_declared_references() {
    let bindings = BTreeMap::from([("task".to_owned(), json!("expected-id"))]);
    let template =
        json!({"$key:task":{"$ref":"task"},"literal":"task","items":[{"id":"a"},{"id":"b"}]});
    let actual = expand(&template, &bindings);
    assert_eq!(actual["expected-id"], "expected-id");
    assert_eq!(actual["literal"], "task");
    assert_eq!(select(&actual, "/items/*/id"), Some(json!(["a", "b"])));
}

#[test]
fn paired_project_fixture_distinguishes_null_from_absence() {
    let data = json!({"null": null, "items": [{"id": null}, {}]});
    assert_eq!(select(&data, "/null"), Some(Value::Null));
    assert_eq!(select(&data, "/missing"), None);
    assert_eq!(select(&data, "/items/*/id"), None);
}
