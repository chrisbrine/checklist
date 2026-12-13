//! CL-626: a container route conflict becomes one owner notice in Needs You and
//! service_info; the owner's cancel dismisses it, and no route is refused.

use super::*;
use checklist_store_owner_service::owner_inbox::{WorkspaceCursorKey, WorkspaceQuery};

const PATH: &str = "/v1/auth/container-route-conflicts";

fn report(binding: &BrokerBinding, codex_kind: &str) -> Value {
    json!({"binding":binding,"container":"agent-box","dir":"/workspaces/x","routes":[
        {"issuer":"agent-box-codex","kind":codex_kind,"workspace":"/workspaces/y"},
        {"issuer":"agent-box-claude","kind":"exact","workspace":"/workspaces/x"}]})
}

fn fresh(binding: &BrokerBinding) -> BrokerBinding {
    let mut binding = binding.clone();
    binding.conversation = Uuid::new_v4().to_string();
    binding
}

async fn needs_you(case: &Case) -> Vec<Value> {
    let query: WorkspaceQuery =
        serde_json::from_value(json!({"surface":"requests","owner_inbox_status":"open"})).unwrap();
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
    let notice = |row: &&Value| row["id"].as_str().is_some_and(|id| id.starts_with("route-conflict:"));
    rows.iter().filter(notice).cloned().collect()
}

async fn notices(case: &Case) -> Value {
    let info = case.http.mcp(&case.root, "service_info", &json!({}), json!({})).await;
    info["host_diagnostics"]["route_conflicts"].clone()
}

async fn record(case: &Case, body: &Value) -> Value {
    let (status, reply) = case.http.machine_post(&case.machine, PATH, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["data"].clone()
}

#[tokio::test]
async fn route_conflict_keeps_one_owner_notice_per_route_set_until_dismissed() {
    let case = Case::new("claude", false, false).await;
    let first = record(&case, &report(&case.binding, "linked")).await;
    assert_eq!((first["recorded"].as_bool(), first["project_id"].as_str()), (Some(true), Some(PROJECT)));
    let id = first["notice_id"].as_str().unwrap().to_owned();
    // A repeated report from another conversation keeps the one notice.
    let again = record(&case, &report(&fresh(&case.binding), "linked")).await;
    assert_eq!((again["notice_id"].as_str(), again["recorded"].as_bool()), (Some(id.as_str()), Some(false)));

    let rows = needs_you(&case).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["id"], id);
    assert_eq!(rows[0]["kind"], "request");
    assert_eq!(rows[0]["blocking"], false);
    assert_eq!(rows[0]["title"], "Container route conflict: /workspaces/x");
    let listed = notices(&case).await;
    assert_eq!(listed.as_array().map(Vec::len), Some(1), "{listed}");
    assert_eq!(listed[0]["request_id"], id);
    assert_eq!((listed[0]["kind"].as_str(), listed[0]["container"].as_str()), (Some("route_conflict"), Some("agent-box")));
    assert_eq!(listed[0]["routes"].as_array().map(Vec::len), Some(2));

    // Both routes keep working: the reporting binding still enrolls a new conversation.
    enroll(&case.fixture, &case.machine, &case.key, &fresh(&case.binding)).await;

    let args = json!({"request_id":id,"expected_revision":1,"reason":"Seen"});
    let mut wire = args.clone();
    wire["project_id"] = json!(PROJECT);
    let (path, method) = ("/v1/commands/human_request_cancel", ("human_request_cancel", Some(PROJECT)));
    let (status, reply) = case.http.signed_in(&case.fixture, path, method, &args, &wire).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(needs_you(&case).await.is_empty());
    assert_eq!(notices(&case).await, json!([]));
    let dismissed = record(&case, &report(&case.binding, "linked")).await;
    assert_eq!((dismissed["recorded"].as_bool(), dismissed["state"].as_str()), (Some(false), Some("canceled")));
    assert!(needs_you(&case).await.is_empty(), "a dismissed route set stays dismissed");

    let changed = record(&case, &report(&case.binding, "prefix")).await;
    assert_eq!(changed["recorded"], true, "a changed route set is a new notice");
    assert_ne!(changed["notice_id"], json!(id));
    assert_eq!(needs_you(&case).await.len(), 1);
}

#[tokio::test]
async fn route_conflict_report_needs_the_machine_and_a_real_conflict() {
    let case = Case::new("claude", false, false).await;
    let (status, _) = case.http.machine_post(&case.root, PATH, &report(&case.binding, "linked")).await;
    assert_ne!(status, StatusCode::OK, "an agent bearer cannot report");
    let mut same = report(&case.binding, "linked");
    same["routes"][0]["workspace"] = json!("/workspaces/x");
    let (status, _) = case.http.machine_post(&case.machine, PATH, &same).await;
    assert_ne!(status, StatusCode::OK, "one approved workspace is no conflict");
    let mut foreign = report(&case.binding, "linked");
    foreign["binding"]["workspace_id"] = json!("not-this-machine");
    let (status, _) = case.http.machine_post(&case.machine, PATH, &foreign).await;
    assert_ne!(status, StatusCode::OK, "the binding must be the machine's own");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.human_requests WHERE id LIKE 'route-conflict:%'")
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
