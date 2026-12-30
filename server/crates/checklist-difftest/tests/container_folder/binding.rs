use super::*;
use checklist_container_folder::{ContainerFolder, ContainerWorkspace};
use checklist_domain::identity::Installation;

pub(super) const PATH: &str = "/workspaces/folder-fixture";
pub(super) const REVOKE: &str = "POST /v1/auth/container-workspaces/{id}/revoke";

fn request(fallback: &BrokerBinding, container: char, path: &str, bind: Value) -> Value {
    json!({"fallback":fallback,"folder":{
        "path":path,"identity":[7,913],"container":container.to_string().repeat(64)
    },"bind":bind})
}

pub(super) fn bind(project: &str, session: &Credentials) -> Value {
    json!({"project_id":project,"session_id":session.issuer_id,
        "generation":session.issuer_generation.parse::<i64>().unwrap(),"configured":[]})
}

pub(super) fn fresh(fallback: &BrokerBinding) -> BrokerBinding {
    let mut binding = fallback.clone();
    binding.conversation = Uuid::new_v4().to_string();
    binding
}

pub(super) async fn create(case: &Case, name: &str) -> String {
    case.http
        .call(
            &case.fixture,
            &case.root,
            "project_create",
            json!({"name":name}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn set_folder(case: &Case, path: &str, project: &str) -> (StatusCode, Value) {
    let body = request(&case.binding, 'a', path, bind(project, &case.root));
    case.http.folder(&case.machine, &body).await
}

async fn resolve_peers(
    case: &Case, machine: &Credentials, fallback: &BrokerBinding, container: char, peers: &[(&Key, &Credentials)],
) -> Option<BrokerBinding> {
    let mut body = request(fallback, container, PATH, Value::Null);
    if !peers.is_empty() {
        let id = case.fixture.store.identity();
        let inst = Installation { server_id: id.server_id, incarnation: id.incarnation };
        let req: ContainerWorkspace = serde_json::from_value(body.clone()).unwrap();
        let sigs: Vec<Value> = peers.iter().map(|(k, p)| {
            let payload = req.peer_payload(inst, issuer(p), issuer(machine)).unwrap();
            json!({"issuer": p.issuer_id, "signature": k.sign_bytes(&serde_jcs::to_vec(&payload).unwrap())})
        }).collect();
        body["peers"] = json!(sigs);
    }
    let (status, reply) = case.http.folder(machine, &body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    if reply["data"].is_null() { None } else { Some(serde_json::from_value(reply["data"]["binding"].clone()).unwrap()) }
}

async fn resolve(case: &Case, machine: &Credentials, fallback: &BrokerBinding, container: char) -> Option<BrokerBinding> {
    let peers: &[(&Key, &Credentials)] = if machine.issuer_id != case.machine.issuer_id { &[(&case.key, &case.machine)] } else { &[] };
    resolve_peers(case, machine, fallback, container, peers).await
}

fn sign_peer(case: &Case, recipient: &Credentials, body: &mut Value) {
    let identity = case.fixture.store.identity();
    let installation = Installation {
        server_id: identity.server_id,
        incarnation: identity.incarnation,
    };
    let request: ContainerWorkspace = serde_json::from_value(body.clone()).unwrap();
    let payload = request
        .peer_payload(installation, issuer(&case.machine), issuer(recipient))
        .unwrap();
    let signature = case.key.sign_bytes(&serde_jcs::to_vec(&payload).unwrap());
    body["peers"] = json!([{"issuer":case.machine.issuer_id,"signature":signature}]);
}

pub(super) fn issuer(credentials: &Credentials) -> (&str, i64) {
    (
        &credentials.issuer_id,
        credentials.issuer_generation.parse().unwrap(),
    )
}

pub(super) async fn assert_primary(case: &Case, agent: &Credentials, project: &str) {
    let (status, result) = case.http.get(agent, "/v1/queries/project_resolve").await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["state"], "registered", "{result}");
    assert_eq!(result["data"]["detail_level"], "scope", "{result}");
    assert_eq!(result["data"]["project_id"], project, "{result}");
    assert!(result["data"].get("projects").is_none(), "{result}");
    assert_same_info(case, agent, &result["data"]).await;
    let url = "/v1/queries/project_resolve?detail_level=full";
    let (full_status, full) = case.http.get(agent, url).await;
    assert_eq!(full_status, StatusCode::OK, "{full}");
    assert_project_ids(&full, &[project]);
}

/// CL-637: service_info reports the resolution that project_resolve gave.
async fn assert_same_info(case: &Case, agent: &Credentials, resolved: &Value) {
    let info = case
        .http
        .mcp(agent, "service_info", &json!({}), json!({}))
        .await;
    let caller = &info["caller"];
    assert_eq!(caller["project_id"], resolved["project_id"], "{info}");
    let source = &caller["project_resolution"]["binding_source"];
    assert_eq!(source, &resolved["binding_source"], "{info}");
}

#[checklist_test_pg::pg_test]
async fn folder_bind_promotes_creator_grant_and_new_conversation_captures_its_project() {
    let case = Case::new("codex", true, false).await;
    let project = create(&case, "Folder workspace").await;
    let (status, first) = set_folder(&case, PATH, &project).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let d = &first["data"];
    assert_eq!((&d["configured"], &d["bound"], &d["binding_mode"], &d["current_session_rebound"]), (&json!(false), &json!(true), &json!("dynamic_folder"), &json!(false)));
    assert!(d["next_step"].as_str().is_some_and(|s| s.contains("fresh conversation")), "{first}");
    assert_eq!(set_folder(&case, PATH, &project).await, (status, first));
    assert!(resolve(&case, &case.machine, &case.binding, 'a').await.is_none());

    let selected = resolve(&case, &case.machine, &fresh(&case.binding), 'a').await.unwrap();
    assert_eq!(selected.workspace_id, format!("agent-project:{project}:{}", case.machine.issuer_id));
    assert_ne!(selected.root_fingerprint, case.binding.root_fingerprint);
    let worker = enroll(&case.fixture, &case.machine, &case.key, &selected).await;
    assert_primary(&case, &worker, &project).await;
    let (_, resolved) = case.http.get(&worker, "/v1/queries/project_resolve").await;
    assert_eq!((&resolved["data"]["binding_source"], &resolved["data"]["selected_by"]), (&json!("folder"), &json!("binding")));
    let task = "folder-capture-work";
    let claim = claim(&case, &project, &worker, task).await;
    let (status, result) = case.http.get(&worker, &format!("/v1/projects/{project}/tickets/{task}?source_attempt=true")).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["source_attempt"], json!({"id":claim["id"],"project_id":project,"workspace_id":selected.workspace_id,"workspace_project_id":project}));
}

async fn sibling(case: &Case) -> (Key, Credentials, BrokerBinding) {
    sibling_with(case, "claude", false).await
}

pub(super) async fn sibling_with(case: &Case, provider: &str, all_projects: bool) -> (Key, Credentials, BrokerBinding) {
    let mut fallback = fresh(&case.binding);
    fallback.provider = provider.into();
    fallback.binding_scope = format!("{provider}_container");
    fallback.workspace_id = format!("sibling-folder-{provider}");
    let mut approval = fixtures::approve_bound_workspace(&fallback, Permission::Write);
    approval.all_projects = all_projects;
    let key = Key::new();
    let machine = case.fixture.enroll_approved_machine(&format!("sibling-machine-{provider}"), &key, approval).await;
    (key, machine, fallback)
}

#[checklist_test_pg::pg_test]
async fn sibling_issuer_attaches_only_in_the_same_container_and_owner_revokes_both() {
    let case = Case::new("codex", false, true).await;
    let project = case.http.create_project(&case.fixture).await;
    let (status, result) = set_folder(&case, PATH, &project).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let original = resolve(&case, &case.machine, &fresh(&case.binding), 'a').await.unwrap();
    let (key, machine, fallback) = sibling(&case).await;
    let existing = enroll(&case.fixture, &machine, &key, &fallback).await;
    let explicit = format!("/v1/queries/project_resolve?project_id={project}");
    assert_eq!(case.http.get(&existing, &explicit).await.0, StatusCode::FORBIDDEN);
    assert!(resolve(&case, &machine, &fresh(&fallback), 'b').await.is_none());
    let second = resolve(&case, &machine, &fresh(&fallback), 'a').await.unwrap();
    assert_eq!((&second.root_ref, &second.root_fingerprint), (&original.root_ref, &original.root_fingerprint));
    assert_ne!(second.workspace_id, original.workspace_id);
    let bound = enroll(&case.fixture, &machine, &key, &second).await;
    assert_primary(&case, &bound, &project).await;
    assert_eq!(case.http.get(&existing, &explicit).await.0, StatusCode::OK);
    // CL-903: all_projects sibling keeps wildcard access intact across peer attach and folder revoke.
    let (wkey, wmach, wfb) = sibling_with(&case, "gemini", true).await;
    let wexisting = enroll(&case.fixture, &wmach, &wkey, &wfb).await;
    assert_eq!(case.http.get(&wexisting, &explicit).await.0, StatusCode::OK);
    let wbound = enroll(&case.fixture, &wmach, &wkey, &resolve_peers(&case, &wmach, &fresh(&wfb), 'a', &[(&case.key, &case.machine), (&key, &machine)]).await.unwrap()).await;
    assert_primary(&case, &wbound, &project).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects")
        .fetch_one(&case.fixture.pool).await.unwrap();
    assert_eq!(count, 3);

    let args = json!({"project_id":project,"root_ref":original.root_ref});
    let path = format!("/v1/auth/container-workspaces/{}/revoke", original.root_ref);
    let (status, result) = case.http.signed(&case.fixture, &path, REVOKE, &args, &json!({"project_id":project})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["revoked_grants"], 3);
    // CL-637 & CL-903: revocation fences folder sessions and propagated grants, preserving all_projects wildcards.
    assert_eq!(case.http.get(&bound, "/v1/queries/project_resolve").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(case.http.get(&wbound, "/v1/queries/project_resolve").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(case.http.get(&existing, &explicit).await.0, StatusCode::FORBIDDEN);
    assert_eq!(case.http.get(&wexisting, &explicit).await.0, StatusCode::OK);
    assert_primary(&case, &existing, PROJECT).await;
    assert!(resolve(&case, &machine, &fresh(&fallback), 'a').await.is_none());
    assert!(resolve(&case, &case.machine, &fresh(&case.binding), 'a').await.is_none());
    assert_primary(&case, &enroll(&case.fixture, &machine, &key, &fresh(&fallback)).await, PROJECT).await;
    assert_eq!(set_folder(&case, PATH, &project).await.0, StatusCode::CONFLICT);
}

#[checklist_test_pg::pg_test]
async fn sibling_folder_rejects_asserted_coordinates_without_the_matching_peer_proof() {
    let case = Case::new("codex", false, false).await;
    let project = create(&case, "Proof-scoped folder").await;
    assert_eq!(set_folder(&case, PATH, &project).await.0, StatusCode::OK);
    let (_, machine, fallback) = sibling(&case).await;
    let mut body = request(&fallback, 'a', PATH, Value::Null);
    assert_eq!(
        case.http.folder(&machine, &body).await.0,
        StatusCode::FORBIDDEN
    );

    sign_peer(&case, &case.machine, &mut body);
    assert_eq!(
        case.http.folder(&machine, &body).await.0,
        StatusCode::FORBIDDEN
    );

    sign_peer(&case, &machine, &mut body);
    body["fallback"]["conversation"] = json!(Uuid::new_v4());
    assert_eq!(
        case.http.folder(&machine, &body).await.0,
        StatusCode::FORBIDDEN
    );

    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2",
    )
    .bind(&machine.issuer_id)
    .bind(&project)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(grants, 0);
}

#[checklist_test_pg::pg_test]
async fn sibling_folder_refuses_issuers_with_different_recorded_physical_hosts() {
    let case = Case::new("codex", false, false).await;
    let project = create(&case, "Different host folder").await;
    assert_eq!(set_folder(&case, PATH, &project).await.0, StatusCode::OK);
    let (_, machine, fallback) = sibling(&case).await;
    for issuer in [&case.machine.issuer_id, &machine.issuer_id] {
        sqlx::query(
            "WITH host AS (
                 INSERT INTO checklist.roster_physical_hosts(computer_id,name,platform)
                 VALUES ($1,$2,'linux') RETURNING computer_id
             )
             UPDATE checklist.identity_machines SET physical_host_id=host.computer_id
             FROM host WHERE issuer_id=$2",
        )
        .bind(Uuid::new_v4())
        .bind(issuer)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    }
    let mut body = request(&fallback, 'a', PATH, Value::Null);
    sign_peer(&case, &machine, &mut body);
    assert_eq!(
        case.http.folder(&machine, &body).await.0,
        StatusCode::FORBIDDEN
    );
}

#[checklist_test_pg::pg_test]
async fn folder_binding_rejects_invalid_locations_conflicting_projects_and_agent_bearers() {
    let case = Case::new("gemini", false, false).await;
    let project = create(&case, "Folder one").await;
    let other = create(&case, "Folder two").await;
    for path in [
        "/tmp/sibling",
        "/workspaces",
        "/workspaces/../escape",
        "/workspaces/one/subdir",
    ] {
        assert_eq!(
            set_folder(&case, path, &project).await.0,
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    let body = request(&case.binding, 'a', PATH, bind(&project, &case.root));
    assert_eq!(
        case.http.folder(&case.root, &body).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(set_folder(&case, PATH, &project).await.0, StatusCode::OK);
    assert_eq!(
        set_folder(&case, PATH, &other).await.0,
        StatusCode::CONFLICT
    );
    let alias = "/workspaces/alias";
    assert_eq!(
        set_folder(&case, alias, &other).await.0,
        StatusCode::CONFLICT
    );
}

#[checklist_test_pg::pg_test]
async fn folder_binding_checks_configured_grants_for_the_same_physical_directory() {
    let case = Case::new("codex", true, false).await;
    let project = create(&case, "Folder with existing approval").await;
    let mut body = request(&case.binding, 'a', PATH, bind(&project, &case.root));
    let approved_path = "/workspaces/existing-alias";
    let folder: ContainerFolder = serde_json::from_value(body["folder"].clone()).unwrap();
    let fingerprint = folder
        .configured_fingerprint("second-root", approved_path)
        .unwrap();
    sqlx::query(
        "UPDATE checklist.workspace_grants SET root_fingerprint=$1 WHERE id='second-workspace'",
    )
    .bind(fingerprint.as_bytes())
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    body["bind"]["configured"] = json!([["second-workspace", approved_path]]);
    let (status, reply) = case.http.folder(&case.machine, &body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
}
