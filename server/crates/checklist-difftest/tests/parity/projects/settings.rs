use crate::{
    assembly::{Admission, Assembly, binding, json_response, response_json, send, sign},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_domain::identity::Envelope;
use checklist_store_identity::Credentials;
use reqwest::{StatusCode, header};
use serde_json::{Value, json};

const SWITCH: &str = include_str!("../../../fixtures/3A0/rule-switch.json");

const METHOD: &str = "project_settings_save";

pub(super) async fn signed_switch_preserves_current_and_historical_custom_policy() {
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
        let saved = change_rule_switch(&server, settings_revision, switch).await;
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

async fn change_rule_switch(server: &Assembly, settings_revision: i64, switch: &str) -> Value {
    let owner = &server.db.owner;
    let args =
        json!({"expected_revision":settings_revision,"policy":{"agent_rule_changes":switch}});
    let admission = server.mint(owner).await;
    let headers = server
        .owner_headers(METHOD, Some(PROJECT), &args, &admission)
        .await;
    let (_, saved) = json_response(
        sign(
            server.command(METHOD, Some(PROJECT), &args, owner, &admission),
            owner,
            &headers,
            &server.db.owner_key,
        ),
        StatusCode::OK,
    )
    .await;
    saved
}

pub(super) async fn owner_switch_current_proof_etag_and_exact_receipt() {
    let server = Assembly::start().await;
    server.db.store.prepare_event_window().await.unwrap();
    let caps = ["settings_read", "project_settings_save"];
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

    let (etag, baseline, revision) =
        check_settings_scope(&server, &worker, &foreign_worker, &path, &foreign).await;
    let args = json!({"expected_revision":revision,"policy":protected});
    let (future, proof, last) = verify_unproved_operations(&server, &worker, &args, revision).await;
    let replay = replay_signed_change(&server, &args, &future, &proof, revision).await;
    let updated = check_updated_settings(&server, &path, &worker, &etag, last).await;
    if let Some(swift) = crate::assembly::reference::paired("2D") {
        compare_swift_settings(
            &server,
            &swift,
            [&baseline["data"], &replay["data"], &updated["data"]],
            last,
        )
        .await;
    }
}

async fn check_settings_scope(
    server: &Assembly,
    worker: &Credentials,
    foreign_worker: &Credentials,
    path: &str,
    foreign: &str,
) -> (header::HeaderValue, Value, i64) {
    let (head, baseline) = json_response(server.get(path, worker), StatusCode::OK).await;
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
            .get(foreign, foreign_worker)
            .header(header::IF_NONE_MATCH, &etag),
        StatusCode::OK,
    )
    .await;
    assert_eq!(foreign_data["data"]["revision"], revision);
    assert_ne!(foreign_tag[header::ETAG], etag);
    let own_reuse = send(
        server
            .get(path, worker)
            .header(header::IF_NONE_MATCH, &etag),
    )
    .await;
    assert_eq!(own_reuse.status(), StatusCode::NOT_MODIFIED);
    let denied = send(
        server
            .get(foreign, worker)
            .header(header::IF_NONE_MATCH, &etag),
    )
    .await;
    assert!(matches!(
        denied.status(),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    (etag, baseline, revision)
}

async fn verify_unproved_operations(
    server: &Assembly,
    worker: &Credentials,
    args: &Value,
    revision: i64,
) -> (Admission, Envelope, i64) {
    let owner = &server.db.owner;
    let worker_admission = server.mint(worker).await;
    let last = visible_event_count(server).await;
    let refusal =
        send(server.command(METHOD, Some(PROJECT), args, worker, &worker_admission)).await;
    assert_eq!(refusal.status(), StatusCode::FORBIDDEN);
    assert_eq!(visible_event_count(server).await, last);
    let future = server.mint(owner).await;
    let stale = server.mint(owner).await;
    let proof = server
        .owner_headers(METHOD, Some(PROJECT), args, &future)
        .await;
    verify_stale_proof(server, args, &future, stale, &proof, last).await;
    verify_missing_proof(server, args, &future, &proof, revision).await;
    (future, proof, last)
}

async fn replay_signed_change(
    server: &Assembly,
    args: &Value,
    future: &Admission,
    proof: &Envelope,
    revision: i64,
) -> Value {
    let owner = &server.db.owner;
    let call = || {
        sign(
            server.command(METHOD, Some(PROJECT), args, owner, future),
            owner,
            proof,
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
    replay
}

async fn compare_swift_settings(
    server: &Assembly,
    swift: &Value,
    snapshots: [&Value; 3],
    last: i64,
) {
    let [baseline, replay, updated] = snapshots;
    for (observed, step) in [
        (baseline, "disabled_readback"),
        (replay, "owner_restores"),
        (updated, "restored_readback"),
    ] {
        let expected = swift.get(step).expect("Swift settings step");
        assert_eq!(
            observed["policy"]["agent_rule_changes"],
            expected["agent_rule_changes"]
        );
        for field in ["revision", "settings_revision", "policy_revision"] {
            let swift_start = swift["disabled_readback"][field].as_i64().unwrap();
            let rust_start = baseline[field].as_i64().unwrap();
            assert_eq!(
                observed[field].as_i64().unwrap() - rust_start,
                expected[field].as_i64().unwrap() - swift_start,
                "{step}/{field}"
            );
        }
    }
    let events: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM checklist.events WHERE project_id=$1 ORDER BY seq")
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

async fn visible_event_count(server: &Assembly) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM checklist.events WHERE project_id=$1")
        .bind(PROJECT)
        .fetch_one(&server.db.pool)
        .await
        .expect("count fixture project events")
}

async fn check_updated_settings(
    server: &Assembly,
    path: &str,
    worker: &Credentials,
    etag: &header::HeaderValue,
    last: i64,
) -> Value {
    let (updated_headers, updated) = json_response(
        server.get(path, worker).header(header::IF_NONE_MATCH, etag),
        StatusCode::OK,
    )
    .await;
    assert_ne!(updated_headers[header::ETAG], *etag);
    assert_eq!(updated["data"]["policy"]["agent_rule_changes"], "allowed");
    assert_eq!(visible_event_count(server).await - last, 2);
    updated
}

async fn verify_missing_proof(
    server: &Assembly,
    args: &Value,
    future: &Admission,
    proof: &Envelope,
    revision: i64,
) {
    let owner = &server.db.owner;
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
        sign(unavailable_proof, owner, proof, &server.db.owner_key),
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
}

async fn verify_stale_proof(
    server: &Assembly,
    args: &Value,
    future: &Admission,
    stale: Admission,
    proof: &Envelope,
    last: i64,
) {
    let owner = &server.db.owner;
    let wrong_proof = Admission {
        id: future.id,
        proof: stale.proof,
    };
    let denied = send(sign(
        server.command(METHOD, Some(PROJECT), args, owner, &wrong_proof),
        owner,
        proof,
        &server.db.owner_key,
    ))
    .await;
    let (_, denied) = response_json(denied, StatusCode::CONFLICT).await;
    assert_eq!(denied["error"]["code"], "COMMAND_ADMISSION_REQUIRED");
    assert_eq!(denied["command_outcome"], "unknown");
    assert_eq!(visible_event_count(server).await, last);
}
