use super::identity_fixture::{OTHER_PROJECT, PROJECT, sign_command};
use super::prompt_contract::{LiveServer, PLAN_TRIAGE, seed_work};
use super::service::{Case, TASK, rejected, success};
use checklist_api::native_handoff as api;
use checklist_domain::identity::BrokerBinding;
use checklist_store_identity::Credentials;
use checklist_store_runtime::native_handoff::{ATTACH, PREPARE, START};
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

const FOLDER_PATH: &str = "/workspaces/cl634-setup-project";

fn folder_body(fallback: &BrokerBinding, path: &str, bind: Value) -> Value {
    json!({
        "fallback": fallback,
        "folder": {"path": path, "identity": [19, 634], "container": "c".repeat(64)},
        "bind": bind,
    })
}

fn bind_payload(project: &str, session: &Credentials) -> Value {
    json!({
        "project_id": project,
        "session_id": session.issuer_id,
        "generation": session.issuer_generation.parse::<i64>().unwrap(),
        "configured": [],
    })
}

#[checklist_test_pg::pg_test]
async fn project_create_and_explicit_folder_binding_avoid_duplicate_creation() {
    let live = LiveServer::start("codex", false).await;
    let args = json!({
        "accent": "teal", "icon": "folder", "key_prefix": "PSP", "name": "Prompt Setup Project",
    });
    live.assert_client_id_refused(&live.worker, "project_create", &args)
        .await;
    let (admission, created) = live.mcp_write(&live.worker, "project_create", &args).await;
    assert_eq!(created["command_outcome"], "succeeded", "{created}");
    let project_id = created["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["data"]["caller_access"], true, "{created}");
    live.assert_lost_reply_recovery(
        &live.worker,
        ("project_create", PROJECT),
        &args,
        &admission,
        &created["data"],
    )
    .await;
    assert_folder_bind_idempotent_and_conflict(&live, &project_id).await;
    assert_fresh_conversation_resolves_bound_folder(&live, &project_id).await;
    let created_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.projects WHERE name=$1")
            .bind("Prompt Setup Project")
            .fetch_one(&live.fixture.pool)
            .await
            .unwrap();
    assert_eq!(created_count, 1);
}

async fn assert_folder_bind_idempotent_and_conflict(live: &LiveServer, project_id: &str) {
    let (status, unbound) = live
        .folder_request(&folder_body(&live.binding, FOLDER_PATH, Value::Null))
        .await;
    assert_eq!(status, StatusCode::OK, "{unbound}");
    assert!(unbound["data"].is_null(), "{unbound}");

    let bind_req = folder_body(
        &live.binding,
        FOLDER_PATH,
        bind_payload(project_id, &live.worker),
    );
    let (status, bound) = live.folder_request(&bind_req).await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    assert_eq!(live.folder_request(&bind_req).await, (status, bound));
    let (_, second) = live
        .mcp_write(
            &live.worker,
            "project_create",
            &json!({"name": "Conflict Target Project", "key_prefix": "CTP"}),
        )
        .await;
    let other_project = second["data"]["id"].as_str().unwrap().to_owned();
    let conflict = folder_body(
        &live.binding,
        FOLDER_PATH,
        bind_payload(&other_project, &live.worker),
    );
    assert_eq!(live.folder_request(&conflict).await.0, StatusCode::CONFLICT);
}

async fn assert_fresh_conversation_resolves_bound_folder(live: &LiveServer, project_id: &str) {
    let mut fresh = live.binding.clone();
    fresh.conversation = Uuid::new_v4().to_string();
    let (_, resolved) = live
        .folder_request(&folder_body(&fresh, FOLDER_PATH, Value::Null))
        .await;
    let binding: BrokerBinding =
        serde_json::from_value(resolved["data"]["binding"].clone()).unwrap();
    let worker = live.fixture.agent(&live.key, &live.machine, &binding).await;
    let seen = live
        .mcp_call(
            &worker,
            "project_resolve",
            &json!({"detail_level": "full"}),
            json!({}),
        )
        .await;
    assert_eq!(seen["state"], "registered", "{seen}");
    assert_eq!(seen["project_id"], project_id, "{seen}");
    assert_eq!(seen["projects"][0]["id"], project_id, "{seen}");
}

#[checklist_test_pg::pg_test]
async fn copied_prompts_refuse_ambiguous_project_and_changed_revision() {
    let live = LiveServer::start("codex", true).await;
    seed_work(&live.fixture).await;
    let resolved = live
        .mcp_call(&live.worker, "project_resolve", &json!({}), json!({}))
        .await;
    assert_eq!(resolved["state"], "ambiguous", "{resolved}");

    let (_, wrong_triage) = live
        .mcp_write(
            &live.worker,
            "triage_orchestrate",
            &json!({
                "action": "start", "expected_revision": 1,
                "project_id": OTHER_PROJECT, "triage_id": PLAN_TRIAGE,
            }),
        )
        .await;
    assert_eq!(wrong_triage["error"]["code"], "NOT_FOUND", "{wrong_triage}");
    let (_, wrong_ticket) = live
        .mcp_write(
            &live.worker,
            ATTACH,
            &json!({"project_id": OTHER_PROJECT, "task_id": TASK}),
        )
        .await;
    assert_eq!(wrong_ticket["error"]["code"], "NOT_FOUND", "{wrong_ticket}");

    sqlx::query("UPDATE checklist.triages SET revision=2 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(PLAN_TRIAGE)
        .execute(&live.fixture.pool)
        .await
        .unwrap();
    let (_, stale_triage) = live
        .mcp_write(
            &live.worker,
            "triage_orchestrate",
            &json!({
                "action": "start", "expected_revision": 1,
                "project_id": PROJECT, "triage_id": PLAN_TRIAGE,
            }),
        )
        .await;
    assert_eq!(
        stale_triage["error"]["code"], "REVISION_CONFLICT",
        "{stale_triage}"
    );
}

#[checklist_test_pg::pg_test]
async fn unavailable_native_route_and_unsent_composer_never_start_or_claim_a_session() {
    let case = Case::with_reporter("codex_desktop", false).await;
    let handoff = success(
        case.worker(
            &case.starter,
            START,
            json!({"task_id": TASK, "expected_revision": 1}),
        )
        .await
        .unwrap(),
    );
    let args = json!({
        "task_id": TASK, "expected_revision": 1,
        "provider": "codex", "attempt_id": handoff["attempt_id"],
    });
    let prepared = success(submit_prepare(&case, &args).await);
    assert_unsent_composer(&handoff, &prepared);

    sqlx::query("UPDATE checklist.tickets SET revision=2 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(TASK)
        .execute(&case.db.pool)
        .await
        .unwrap();
    rejected(submit_prepare(&case, &args).await, "REVISION_CONFLICT");

    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.attempts),
                (SELECT count(*) FROM checklist.workflow_records WHERE family='task_session')",
    )
    .fetch_one(&case.db.pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0));
}

fn assert_unsent_composer(handoff: &Value, prepared: &Value) {
    assert_eq!(
        (
            &handoff["state"],
            &handoff["started"],
            &handoff["fallback"]["kind"],
            &handoff["fallback"]["owner_send_required"],
        ),
        (
            &json!("unavailable"),
            &json!(false),
            &json!("composer_owner_send"),
            &json!(true),
        ),
        "{handoff}"
    );
    assert!(handoff.get("thread_id").is_none() && handoff.get("host_request").is_none());
    let step = handoff["fallback"]["owner_step"].as_str().unwrap();
    assert!(
        step.contains("Codex did not start.")
            && step.contains("an unsent composer draft is not a running session"),
        "{step}"
    );
    assert_eq!(
        (
            &prepared["started"],
            &prepared["owner_send_required"],
            &prepared["claim_acquired"],
            &prepared["assignment_changed"],
        ),
        (&json!(false), &json!(true), &json!(false), &json!(false)),
        "{prepared}"
    );
    assert!(prepared.get("thread_id").is_none());
}

async fn submit_prepare(case: &Case, args: &Value) -> checklist_store_admission::Receipt {
    let signed = sign_command(&case.db, PREPARE, Some(PROJECT), args).await;
    api::submit(
        &case.db.service,
        &case.db.owner.access_token,
        PROJECT,
        PREPARE,
        args,
        signed.mutation(),
    )
    .await
    .unwrap()
}
