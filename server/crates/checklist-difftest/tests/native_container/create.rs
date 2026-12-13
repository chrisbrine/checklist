//! CL-585: agents create projects through the MCP command route without owner proof.

use super::*;
use checklist_domain::identity::Audience;

const NAME: &str = "Agent created fixture project";

fn create_args() -> Value {
    json!({"name":NAME,"key_prefix":"ACF","accent":"teal","icon":"flag"})
}

async fn create(case: &Case, agent: &Credentials, args: &Value) -> (StatusCode, Value) {
    case.http
        .command(&case.fixture, agent, "project_create", args)
        .await
}

async fn count_named(case: &Case) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM checklist.projects WHERE name=$1")
        .bind(NAME)
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap()
}

async fn owner_grant(case: &Case, project: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL)",
    )
    .bind(project)
    .bind(&case.fixture.owner.issuer_id)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn agent_creates_a_project_without_owner_proof_and_continues_setup() {
    let case = Case::new("claude", false, true).await;
    let admission = case
        .fixture
        .service
        .mint(&case.root.access_token, Audience::Agent)
        .await
        .unwrap();
    let path = "/v1/commands/project_create";
    let (status, first) = case
        .http
        .admitted_post(&case.root, path, &create_args(), &admission)
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let project = first["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(first["data"]["caller_access"], true, "{first}");
    assert_eq!(first["data"]["accent"], "teal", "{first}");
    assert_eq!(first["data"]["icon"], "flag", "{first}");

    // A replay of the same command returns the first outcome and adds nothing.
    let (status, replay) = case
        .http
        .admitted_post(&case.root, path, &create_args(), &admission)
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["data"]["id"], project.as_str());
    assert_eq!(count_named(&case).await, 1);

    assert!(owner_grant(&case, &project).await);
    case.assert_projects(&[PROJECT, OTHER_PROJECT, &project])
        .await;
    let other = case.independent_reviewer().await;
    let (status, body) = case.http.get(&other, "/v1/projects").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_project_ids(&body, &[PROJECT, OTHER_PROJECT, &project]);

    let edited = case
        .http
        .call(
            &case.fixture,
            &case.root,
            "project_edit",
            json!({"project_id":project,"expected_revision":1,"name":"Renamed by its agent"}),
        )
        .await;
    assert_eq!(edited["name"], "Renamed by its agent", "{edited}");
}

#[tokio::test]
async fn agent_project_create_keeps_capability_and_root_limits() {
    let case = Case::new("claude", false, true).await;
    let mut narrow = case.binding.clone();
    narrow.conversation = Uuid::new_v4().to_string();
    narrow.capabilities = ["project_list".into()].into();
    let reader = enroll(&case.fixture, &case.machine, &case.key, &narrow).await;
    let (status, reply) = create(&case, &reader, &create_args()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(count_named(&case).await, 0);

    let mut rooted = create_args();
    rooted["root_path"] = json!("/workspaces/agent-fixture");
    let (status, reply) = create(&case, &case.root, &rooted).await;
    assert_ne!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["error"]["code"], "FILE_ACCESS_REQUIRED", "{reply}");
    assert_eq!(count_named(&case).await, 0);
}

#[tokio::test]
async fn agent_project_create_stops_at_the_installation_ceiling() {
    let case = Case::new("claude", false, true).await;
    sqlx::query(
        "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
            policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
            next_ticket_number,next_epic_number,next_triage_number)
         SELECT 'ceiling-'||g,1,'Ceiling '||g,'CEIL','allowed',1,1,1,1,30,1,1,1
         FROM generate_series(1,1024-(SELECT count(*) FROM checklist.projects)) g",
    )
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let (status, reply) = create(&case, &case.root, &create_args()).await;
    assert_ne!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["error"]["code"], "PROJECT_LIMIT", "{reply}");
    assert_eq!(count_named(&case).await, 0);
}

#[tokio::test]
async fn caller_without_all_project_access_creates_and_learns_it_has_none() {
    let case = Case::new("claude", false, false).await;
    let (status, reply) = create(&case, &case.root, &create_args()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let project = reply["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["data"]["caller_access"], false, "{reply}");
    assert!(owner_grant(&case, &project).await);
    case.assert_projects(&[PROJECT]).await;
    case.assert_refused(&project).await;
}
