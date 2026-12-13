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

/// The project_created event names the agent session, carries no owner proof and says origin agent.
async fn assert_agent_event(case: &Case, project: &str) {
    let (actor, proofless, origin): (String, bool, Option<String>) = sqlx::query_as(
        "SELECT actor::text, owner_proof_id IS NULL, payload->>'origin' FROM checklist.events
         WHERE project_id=$1 AND kind='project_created'",
    )
    .bind(project)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(actor, case.root.issuer_id);
    assert!(proofless);
    assert_eq!(origin.as_deref(), Some("agent"));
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
    assert_agent_event(&case, &project).await;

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

/// Without all_projects, the creator's machine gets a project-only workspace grant,
/// so the creator and the machine's other live container sessions act there.
#[tokio::test]
async fn creator_machine_gets_access_without_all_projects() {
    let case = Case::new("claude", false, false).await;
    let (status, reply) = create(&case, &case.root, &create_args()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let project = reply["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(reply["data"]["caller_access"], true, "{reply}");
    assert!(owner_grant(&case, &project).await);
    case.assert_projects(&[PROJECT, &project]).await;
    let edit = json!({"project_id":project,"expected_revision":1,"name":"Edited by its agent"});
    let edited = case
        .http
        .call(&case.fixture, &case.root, "project_edit", edit)
        .await;
    assert_eq!(edited["name"], "Edited by its agent", "{edited}");
}

/// A project created before creator access existed is adopted on a repeated
/// create with the same name and key prefix instead of being duplicated.
#[tokio::test]
async fn repeated_create_adopts_the_machines_unreachable_project() {
    let case = Case::new("claude", false, false).await;
    let (_, first) = create(&case, &case.root, &create_args()).await;
    let project = first["data"]["id"].as_str().unwrap().to_owned();
    // Model a pre-fix create: no creator workspace or grants exist.
    for query in [
        "DELETE FROM checklist.session_projects WHERE project_id=$1",
        "DELETE FROM checklist.project_grants WHERE project_id=$1 AND workspace_id IS NOT NULL",
        "DELETE FROM checklist.identity_workspace_capabilities WHERE workspace_id IN
         (SELECT id FROM checklist.workspace_grants WHERE project_id=$1)",
        "DELETE FROM checklist.workspace_grants WHERE project_id=$1",
    ] {
        sqlx::query(query)
            .bind(&project)
            .execute(&case.fixture.pool)
            .await
            .unwrap();
    }
    case.assert_refused(&project).await;
    // Adoption accepts only what a create accepts.
    let mut rooted = create_args();
    rooted["root_path"] = json!("/workspaces/agent-fixture");
    let (_, refused) = create(&case, &case.root, &rooted).await;
    assert_eq!(
        refused["error"]["code"], "FILE_ACCESS_REQUIRED",
        "{refused}"
    );
    let mut long_icon = create_args();
    long_icon["icon"] = json!("é".repeat(51));
    let (_, refused) = create(&case, &case.root, &long_icon).await;
    assert_eq!(refused["error"]["code"], "INVALID_INPUT", "{refused}");
    let (status, again) = create(&case, &case.root, &create_args()).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["data"]["id"], project.as_str(), "{again}");
    assert_eq!(again["data"]["adopted"], true, "{again}");
    assert_eq!(again["data"]["caller_access"], true, "{again}");
    assert_eq!(count_named(&case).await, 1);
    case.assert_projects(&[PROJECT, &project]).await;
}

/// A revoked creator grant is never re-granted or disclosed through adoption.
#[tokio::test]
async fn repeated_create_never_adopts_a_revoked_project() {
    let case = Case::new("claude", false, false).await;
    let (_, first) = create(&case, &case.root, &create_args()).await;
    let project = first["data"]["id"].as_str().unwrap().to_owned();
    for query in [
        "UPDATE checklist.workspace_grants SET revoked_at=now() WHERE project_id=$1",
        "UPDATE checklist.project_grants SET revoked_at=now()
         WHERE project_id=$1 AND workspace_id IS NOT NULL",
    ] {
        sqlx::query(query)
            .bind(&project)
            .execute(&case.fixture.pool)
            .await
            .unwrap();
    }
    case.assert_refused(&project).await;
    let (status, again) = create(&case, &case.root, &create_args()).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_ne!(again["data"]["id"], project.as_str(), "{again}");
    assert!(again["data"]["adopted"].is_null(), "{again}");
    assert_eq!(count_named(&case).await, 2);
    case.assert_refused(&project).await;
}

/// The creator's machine grant carries the creator's own effective capabilities.
#[tokio::test]
async fn narrow_creator_gains_nothing_beyond_its_capabilities() {
    let case = Case::new("claude", false, false).await;
    let mut narrow = case.binding.clone();
    narrow.conversation = Uuid::new_v4().to_string();
    narrow.capabilities = ["project_create".into(), "project_list".into()].into();
    let creator = enroll(&case.fixture, &case.machine, &case.key, &narrow).await;
    let (status, reply) = create(&case, &creator, &create_args()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let project = reply["data"]["id"].as_str().unwrap().to_owned();
    let caps: Value = sqlx::query_scalar(
        "SELECT capabilities FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(&project)
    .bind(MACHINE_ID)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(caps, json!(["project_create", "project_list"]));
    let edit = json!({"project_id":project,"expected_revision":1,"name":"Not allowed"});
    for agent in [&creator, &case.root] {
        let (status, refused) = case
            .http
            .command(&case.fixture, agent, "project_edit", &edit)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    }
}
