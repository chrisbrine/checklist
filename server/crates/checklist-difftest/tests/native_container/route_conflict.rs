//! CL-626: a container route conflict becomes one project-scoped owner notice in
//! Needs You and service_info; snooze and cancel work, answer actions are omitted,
//! uninvolved providers cannot file into unrelated projects, and no route is refused.

use super::*;
use checklist_store_owner_service::owner_inbox::{WorkspaceCursorKey, WorkspaceQuery};
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};

const PATH: &str = "/v1/auth/container-route-conflicts";
const SECOND_MACHINE: &str = "agent-box-codex";

fn report_for(binding: &BrokerBinding, first: &str, second: &str, codex_kind: &str) -> Value {
    json!({"binding":binding,"container":"agent-box","dir":"/workspaces/x","routes":[
        {"issuer":second,"kind":codex_kind,"workspace":"/workspaces/y"},
        {"issuer":first,"kind":"exact","workspace":"/workspaces/x"}]})
}

fn fresh(binding: &BrokerBinding) -> BrokerBinding {
    let mut binding = binding.clone();
    binding.conversation = Uuid::new_v4().to_string();
    binding
}

async fn enroll_peer_machine(
    case: &Case,
    machine_id: &str,
    provider: &str,
    project: &str,
    workspace_id: &str,
) -> (Key, Credentials, BrokerBinding, Credentials) {
    let mut binding = container_binding(provider);
    binding.workspace_id = workspace_id.into();
    binding.root_ref = format!("{workspace_id}-root");
    binding.root_fingerprint = Digest::hash(workspace_id.as_bytes());
    binding.roles = ["worker".into()].into();
    binding.capabilities = ["full".into()].into();
    let mut approval = machine_approval(Permission::Write);
    approval.providers = [provider.into()].into();
    approval.workspaces[0].id = binding.workspace_id.clone();
    approval.workspaces[0].project_id = project.into();
    approval.workspaces[0].root_ref = binding.root_ref.clone();
    approval.workspaces[0].root_fingerprint = binding.root_fingerprint;
    approval.workspaces[0].binding_scope = binding.binding_scope.clone();
    approval.workspaces[0].capabilities = binding.capabilities.clone();
    let key = Key::new();
    let machine = case
        .fixture
        .enroll_approved_machine(machine_id, &key, approval)
        .await;
    let agent = enroll(&case.fixture, &machine, &key, &binding).await;
    (key, machine, binding, agent)
}

async fn needs_you(case: &Case, status: &str) -> Vec<Value> {
    let query: WorkspaceQuery =
        serde_json::from_value(json!({"surface":"requests","owner_inbox_status":status})).unwrap();
    let page = checklist_store_runtime::owner_inbox::workspace(
        &case.fixture.store,
        case.fixture.service.clone(),
        &case.fixture.owner.access_token,
        &query,
        &WorkspaceCursorKey::new(1, &[1; 32]),
    )
    .await
    .unwrap();
    let rows = page["owner_inbox"]["rows"].as_array().unwrap();
    let notice = |row: &&Value| {
        row["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("route-conflict:"))
    };
    rows.iter().filter(notice).cloned().collect()
}

async fn request_detail(case: &Case, project: &str, id: &str) -> Value {
    let projection = case
        .fixture
        .service
        .communication_read(
            &case.fixture.owner.access_token,
            CommunicationRead::Request {
                project,
                request: id,
            },
        )
        .await
        .unwrap();
    let CommunicationProjection::Json(detail) = projection else {
        panic!("expected request detail JSON");
    };
    detail
}

async fn notices_for(case: &Case, agent: &Credentials) -> Value {
    let info = case
        .http
        .mcp(agent, "service_info", &json!({}), json!({}))
        .await;
    info["host_diagnostics"]["route_conflicts"].clone()
}

async fn record_with(case: &Case, machine: &Credentials, body: &Value) -> Value {
    let (status, reply) = case.http.machine_post(machine, PATH, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["data"].clone()
}

async fn signed_request_cmd(case: &Case, method: &str, project: &str, args: &Value) -> Value {
    let mut wire = args.clone();
    wire["project_id"] = json!(project);
    let path = format!("/v1/commands/{method}");
    let (status, reply) = case
        .http
        .signed_in(&case.fixture, &path, (method, Some(project)), args, &wire)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply
}

#[tokio::test]
async fn route_conflict_keeps_one_owner_notice_per_project_with_valid_owner_actions() {
    let case = Case::new("claude", false, false).await;
    let (_, peer_machine, peer_binding, _) =
        enroll_peer_machine(&case, SECOND_MACHINE, "codex", PROJECT, "peer-same-project").await;
    let first = record_with(
        &case,
        &case.machine,
        &report_for(&case.binding, MACHINE_ID, SECOND_MACHINE, "linked"),
    )
    .await;
    assert_eq!(
        (first["recorded"].as_bool(), first["project_id"].as_str()),
        (Some(true), Some(PROJECT))
    );
    let id = first["notice_id"].as_str().unwrap().to_owned();
    let peer_dup = record_with(
        &case,
        &peer_machine,
        &report_for(&peer_binding, MACHINE_ID, SECOND_MACHINE, "linked"),
    )
    .await;
    assert_eq!(
        (
            peer_dup["notice_id"].as_str(),
            peer_dup["project_id"].as_str(),
            peer_dup["recorded"].as_bool()
        ),
        (Some(id.as_str()), Some(PROJECT), Some(false))
    );
    assert_eq!(needs_you(&case, "open").await.len(), 1);
    assert_eq!(
        notices_for(&case, &case.root)
            .await
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    enroll(
        &case.fixture,
        &case.machine,
        &case.key,
        &fresh(&case.binding),
    )
    .await;
    exercise_snooze_and_dismiss(&case, &id).await;
}

async fn exercise_snooze_and_dismiss(case: &Case, id: &str) {
    assert_eq!(
        request_detail(case, PROJECT, id).await["owner_actions"],
        json!(["snooze", "cancel"])
    );
    signed_request_cmd(
        case,
        "human_request_snooze",
        PROJECT,
        &json!({"request_id":id,"expected_revision":1,"snoozed":true}),
    )
    .await;
    assert_eq!(
        request_detail(case, PROJECT, id).await["owner_actions"],
        json!(["unsnooze", "cancel"])
    );
    assert_eq!(needs_you(case, "snoozed").await.len(), 1);
    signed_request_cmd(
        case,
        "human_request_snooze",
        PROJECT,
        &json!({"request_id":id,"expected_revision":2,"snoozed":false}),
    )
    .await;
    signed_request_cmd(
        case,
        "human_request_cancel",
        PROJECT,
        &json!({"request_id":id,"expected_revision":3,"reason":"Seen"}),
    )
    .await;
    assert_eq!(
        request_detail(case, PROJECT, id).await["owner_actions"],
        json!([])
    );
    assert!(needs_you(case, "open").await.is_empty());
    assert_eq!(notices_for(case, &case.root).await, json!([]));
    let dismissed = record_with(
        case,
        &case.machine,
        &report_for(&case.binding, MACHINE_ID, SECOND_MACHINE, "linked"),
    )
    .await;
    assert_eq!(
        (dismissed["recorded"].as_bool(), dismissed["state"].as_str()),
        (Some(false), Some("canceled"))
    );
    let changed = record_with(
        case,
        &case.machine,
        &report_for(&case.binding, MACHINE_ID, SECOND_MACHINE, "prefix"),
    )
    .await;
    assert_eq!(changed["recorded"], true);
    assert_ne!(changed["notice_id"], json!(id));
}

async fn record_linked(case: &Case, machine: &Credentials, binding: &BrokerBinding) -> Value {
    let body = report_for(binding, MACHINE_ID, SECOND_MACHINE, "linked");
    record_with(case, machine, &body).await
}

#[tokio::test]
async fn two_project_conflict_scopes_notices_per_project_without_leak_or_suppression() {
    let case = Case::new("claude", false, false).await;
    let (_, machine_b, binding_b, agent_b) = enroll_peer_machine(
        &case,
        SECOND_MACHINE,
        "codex",
        OTHER_PROJECT,
        "ws-other-project",
    )
    .await;
    let first = record_linked(&case, &case.machine, &case.binding).await;
    let second = record_linked(&case, &machine_b, &binding_b).await;
    assert_eq!(
        (first["recorded"].as_bool(), first["project_id"].as_str()),
        (Some(true), Some(PROJECT))
    );
    assert_eq!(
        (second["recorded"].as_bool(), second["project_id"].as_str()),
        (Some(true), Some(OTHER_PROJECT))
    );
    assert_ne!(first["notice_id"], second["notice_id"]);
    assert_eq!(
        notices_for(&case, &case.root).await[0]["request_id"],
        first["notice_id"]
    );
    assert_eq!(
        notices_for(&case, &agent_b).await[0]["request_id"],
        second["notice_id"]
    );
    assert_eq!(needs_you(&case, "open").await.len(), 2);
    let cancel = json!({"request_id":first["notice_id"],"expected_revision":1,"reason":"Seen A"});
    signed_request_cmd(&case, "human_request_cancel", PROJECT, &cancel).await;
    assert_eq!(notices_for(&case, &case.root).await, json!([]));
    assert_eq!(
        notices_for(&case, &agent_b).await.as_array().map(Vec::len),
        Some(1)
    );
    let dup_b = record_linked(&case, &machine_b, &binding_b).await;
    assert_eq!(
        (dup_b["project_id"].as_str(), dup_b["state"].as_str()),
        (Some(OTHER_PROJECT), Some("pending"))
    );
    assert_eq!(dup_b["recorded"], false);
}

#[tokio::test]
async fn route_conflict_rejects_uninvolved_machines_and_bad_bounds() {
    let case = Case::new("claude", false, false).await;
    let (_, third_machine, third_binding, _) = enroll_peer_machine(
        &case,
        "agent-box-gemini",
        "gemini",
        OTHER_PROJECT,
        "ws-fallback",
    )
    .await;
    let valid = report_for(&case.binding, MACHINE_ID, SECOND_MACHINE, "linked");
    assert_ne!(
        case.http.machine_post(&case.root, PATH, &valid).await.0,
        StatusCode::OK
    );
    let uninvolved = report_for(&third_binding, MACHINE_ID, SECOND_MACHINE, "linked");
    assert_eq!(
        case.http
            .machine_post(&third_machine, PATH, &uninvolved)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let mut relative = valid.clone();
    relative["routes"][0]["workspace"] = json!("workspaces/y");
    let mut oversized = valid.clone();
    oversized["container"] = json!("c".repeat(129));
    let mut foreign = valid;
    foreign["binding"]["workspace_id"] = json!("not-this-machine");
    for (body, expected) in [
        (relative, StatusCode::BAD_REQUEST),
        (oversized, StatusCode::BAD_REQUEST),
        (foreign, StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            case.http.machine_post(&case.machine, PATH, &body).await.0,
            expected
        );
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.human_requests WHERE id LIKE 'route-conflict:%'",
    )
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn route_conflict_caps_open_notices_per_project() {
    let case = Case::new("claude", false, false).await;
    for index in 0..64 {
        sqlx::query(
            "INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,
               requester_label,form_revision,blocking,state,created_at,form,details)
             VALUES($1,$2,1,NULL,'system','Checklist container host',1,false,'pending',
               clock_timestamp(),'{\"title\":\"t\",\"questions\":[],\"file_requests\":[],\"blocking\":false}',
               '{\"host_diagnostic\":{\"kind\":\"route_conflict\",\"container\":\"agent-box\",\"dir\":\"/workspaces/s\",\"routes\":[]}}')",
        )
        .bind(PROJECT)
        .bind(format!("route-conflict:seed-{index:02}"))
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    }
    let valid = report_for(&case.binding, MACHINE_ID, SECOND_MACHINE, "linked");
    let capped = record_with(&case, &case.machine, &valid).await;
    assert_eq!(
        (capped["recorded"].as_bool(), capped["state"].as_str()),
        (Some(false), Some("capped"))
    );
    assert_eq!(
        notices_for(&case, &case.root)
            .await
            .as_array()
            .map(Vec::len),
        Some(20)
    );
}
