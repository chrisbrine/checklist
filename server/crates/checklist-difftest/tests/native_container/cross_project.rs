#[path = "batch_receipt.rs"]
mod batch_receipt;
#[path = "browser.rs"]
mod browser;
#[path = "create.rs"]
mod create;
#[path = "edge.rs"]
mod edge;
#[path = "file_scopes.rs"]
mod file_scopes;
#[path = "folder_binding.rs"]
mod folder_binding;
#[path = "http.rs"]
mod http;
#[path = "notes.rs"]
mod notes;
#[path = "resolution.rs"]
mod resolution;
#[path = "revocation.rs"]
mod revocation;
#[path = "route_conflict.rs"]
mod route_conflict;
#[path = "search.rs"]
mod search;
#[path = "setup.rs"]
mod setup;
#[path = "source.rs"]
mod source;
#[path = "work.rs"]
mod work;

use super::{container_binding, fixtures::OTHER_PROJECT, *};
use checklist_store_activity_service::activity::CursorKey;
use checklist_store_runtime::identity::AgentEnroll;
use http::Http;
use reqwest::StatusCode;

struct Case {
    fixture: Fixture,
    http: Http,
    key: Key,
    machine: Credentials,
    binding: BrokerBinding,
    root: Credentials,
    child: Credentials,
}

impl Case {
    async fn new(provider: &str, sibling: bool, all_projects: bool) -> Self {
        Self::with_key(provider, sibling, all_projects, Key::new()).await
    }

    async fn with_key(provider: &str, sibling: bool, all_projects: bool, key: Key) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let http = Http::start(&fixture).await;
        let mut binding = container_binding(provider);
        binding.roles = ["worker".into()].into();
        binding.capabilities = ["full".into()].into();
        let mut approval = machine_approval(Permission::Write);
        approval.all_projects = all_projects;
        approval.providers = [provider.into()].into();
        let primary = &mut approval.workspaces[0];
        primary.binding_scope.clone_from(&binding.binding_scope);
        primary.capabilities.clone_from(&binding.capabilities);
        if sibling {
            let mut secondary = primary.clone();
            secondary.project_id = OTHER_PROJECT.into();
            secondary.id = "second-workspace".into();
            secondary.root_ref = "second-root".into();
            secondary.root_fingerprint = Digest::hash(b"secondary fixture root");
            approval.workspaces.push(secondary);
        }
        let machine = fixture
            .enroll_approved_machine(MACHINE_ID, &key, approval)
            .await;
        let root = enroll(&fixture, &machine, &key, &binding).await;
        let child = enroll(
            &fixture,
            &machine,
            &key,
            &child_binding(&binding, &root, "first"),
        )
        .await;
        Self {
            fixture,
            http,
            key,
            machine,
            binding,
            root,
            child,
        }
    }

    async fn independent_reviewer(&self) -> Credentials {
        let mut binding = self.binding.clone();
        binding.conversation = Uuid::new_v4().to_string();
        let root = enroll(&self.fixture, &self.machine, &self.key, &binding).await;
        enroll(
            &self.fixture,
            &self.machine,
            &self.key,
            &child_binding(&binding, &root, "reviewer"),
        )
        .await
    }

    async fn reenroll(&mut self) {
        let root = enroll(&self.fixture, &self.machine, &self.key, &self.binding).await;
        let binding = child_binding(&self.binding, &root, "first");
        let child = enroll(&self.fixture, &self.machine, &self.key, &binding).await;
        assert_eq!(root.issuer_id, self.root.issuer_id);
        assert_eq!(child.issuer_id, self.child.issuer_id);
        assert_ne!(root.issuer_generation, self.root.issuer_generation);
        assert_ne!(child.issuer_generation, self.child.issuer_generation);
        self.root = root;
        self.child = child;
    }

    async fn assert_projects(&self, expected: &[&str]) {
        for session in [&self.root, &self.child] {
            let (status, body) = self.http.get(session, "/v1/projects").await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_project_ids(&body, expected);
        }
    }

    async fn assert_object(&self, agent: &Credentials, project: &str, allowed: bool) {
        for (role, action) in [
            ("worker", "attachment_add"),
            ("reviewer", "review_evidence_add"),
        ] {
            let has_access: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.object_authority($1,$2,false,$3,$4,true))",
            )
            .bind(&agent.issuer_id)
            .bind(project)
            .bind(role)
            .bind(action)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap();
            assert_eq!(has_access, allowed, "{project}/{role}/{action}");
        }
    }

    async fn assert_refused(&self, project: &str) {
        for agent in [&self.root, &self.child] {
            let (status, _) = self
                .http
                .get(agent, &format!("/v1/projects/{project}/tickets"))
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{project}");
            self.assert_object(agent, project, false).await;
        }
    }
}

fn assert_project_ids(body: &Value, expected: &[&str]) {
    let rows = body["data"]["projects"].as_array().expect("project list");
    assert_eq!(rows.len(), expected.len(), "{body}");
    for project in expected {
        let present = rows.iter().any(|row| row["id"] == *project);
        assert!(present, "{project}: {rows:?}");
    }
}

fn child_binding(root: &BrokerBinding, parent: &Credentials, id: &str) -> BrokerBinding {
    let mut binding = root.clone();
    binding.subagent = Some(id.into());
    binding.parent_session = Some(parent.issuer_id.clone());
    binding
}

async fn enroll(
    f: &Fixture,
    machine: &Credentials,
    key: &Key,
    binding: &BrokerBinding,
) -> Credentials {
    let mut envelope = host_attestation::challenge(&f.service, &machine.access_token, binding)
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    host_attestation::enroll(
        &f.service,
        &machine.access_token,
        AgentEnroll {
            challenge_id: envelope.challenge_id,
            command_id: envelope.command_id,
            binding: binding.clone(),
            signature: key.sign(&envelope),
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn container_children_require_verified_parent_lineage_for_every_provider() {
    for provider in ["claude", "codex", "gemini"] {
        let case = Case::new(provider, false, false).await;
        assert_ne!(case.child.issuer_id, case.root.issuer_id);
        assert_invalid_lineage(&case).await;
    }
}

async fn assert_invalid_lineage(case: &Case) {
    let parent = Some(case.root.issuer_id.clone());
    for (subagent, parent) in [
        (Some("child".into()), None),
        (None, parent),
        (Some("child".into()), Some("parent".into())),
        (Some("child".into()), Some(Uuid::new_v4().to_string())),
    ] {
        let mut bad = case.binding.clone();
        bad.subagent = subagent;
        bad.parent_session = parent;
        assert_challenge_refused(case, &case.machine, &bad).await;
    }
    let mut wrong = child_binding(&case.binding, &case.root, "first");
    wrong.conversation = Uuid::new_v4().to_string();
    assert_challenge_refused(case, &case.machine, &wrong).await;

    let mut approval = crate::fixtures::approve_bound_workspace(&case.binding, Permission::Write);
    approval.workspaces[0].id = "foreign-workspace".into();
    let foreign = case
        .fixture
        .enroll_approved_machine("foreign-machine", &Key::new(), approval)
        .await;
    let mut wrong = child_binding(&case.binding, &case.root, "first");
    wrong.workspace_id = "foreign-workspace".into();
    assert_challenge_refused(case, &foreign, &wrong).await;
}

async fn assert_challenge_refused(case: &Case, machine: &Credentials, binding: &BrokerBinding) {
    let result =
        host_attestation::challenge(&case.fixture.service, &machine.access_token, binding).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn sibling_projects_support_reads_writes_and_object_authority() {
    let mut case = Case::new("codex", true, false).await;
    let unrelated = case.http.create_project(&case.fixture).await;
    case.assert_projects(&[PROJECT, OTHER_PROJECT]).await;
    case.assert_refused(&unrelated).await;
    assert_parity(&mut case, &[OTHER_PROJECT]).await;
}

async fn assert_parity(case: &mut Case, projects: &[&str]) {
    let reviewer = case.independent_reviewer().await;
    let mut work = Vec::new();
    let mut notes = Vec::new();
    for project in projects {
        assert_sessions(case, project).await;
        work.push(work::claim_project(case, project).await);
        notes.extend(notes::send_project(case, project).await);
    }
    notes::assert_inboxes(case, &notes, false).await;
    case.reenroll().await;
    notes::assert_inboxes(case, &notes, true).await;
    for claims in work {
        claims.submit_and_review(case, &reviewer).await;
    }
}

async fn assert_sessions(case: &Case, project: &str) {
    for agent in [&case.root, &case.child] {
        case.assert_object(agent, project, true).await;
        let cursor = CursorKey::new(1, [1; 32]);
        let sessions = case
            .fixture
            .service
            .session_list(&agent.access_token, project, &json!({}), &cursor)
            .await
            .unwrap();
        let rows = sessions["sessions"].as_array().unwrap();
        assert!(rows.iter().any(|row| row["id"] == case.root.issuer_id));
        assert!(rows.iter().any(|row| row["id"] == case.child.issuer_id));
    }
}

#[tokio::test]
async fn approval_all_projects_grants_existing_and_new_projects_without_archived_projects() {
    let mut case = Case::new("claude", false, true).await;
    case.assert_projects(&[PROJECT, OTHER_PROJECT]).await;
    let future = case.http.create_project(&case.fixture).await;
    case.assert_projects(&[PROJECT, OTHER_PROJECT, &future])
        .await;
    assert_parity(&mut case, &[OTHER_PROJECT, &future]).await;
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(&future)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    case.assert_refused(&future).await;
}

#[tokio::test]
async fn signed_scope_replacement_grants_and_revokes_only_wildcard_projects() {
    let case = Case::new("claude", true, false).await;
    let existing = case.http.create_project(&case.fixture).await;
    let archived = case.http.create_project(&case.fixture).await;
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(&archived)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["full"], Some(true))
        .await;
    let future = case.http.create_project(&case.fixture).await;
    case.assert_projects(&[PROJECT, OTHER_PROJECT, &existing, &future])
        .await;
    case.assert_refused(&archived).await;
    for project in [&existing, &future] {
        assert_wildcard(&case, project).await;
    }
    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["project_list"], None)
        .await;
    case.assert_object(&case.child, OTHER_PROJECT, false).await;
    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["full"], Some(false))
        .await;
    case.assert_projects(&[PROJECT, OTHER_PROJECT]).await;
    case.assert_object(&case.child, OTHER_PROJECT, true).await;
    case.assert_refused(&existing).await;
    case.assert_refused(&future).await;
    assert_ordinals(&case).await;
    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["full"], Some(true))
        .await;
    assert_wildcard(&case, &future).await;
    assert_ordinals(&case).await;
}

async fn assert_wildcard(case: &Case, project: &str) {
    for agent in [&case.root, &case.child] {
        let (status, reply) = case
            .http
            .get(agent, &format!("/v1/projects/{project}/tickets"))
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        case.assert_object(agent, project, true).await;
    }
}

async fn assert_ordinals(case: &Case) {
    for agent in [&case.root, &case.child] {
        let ordinals: Vec<i32> = sqlx::query_scalar(
            "SELECT inbox_ordinal FROM checklist.session_projects WHERE session_id=$1 ORDER BY inbox_ordinal"
        )
        .bind(&agent.issuer_id).fetch_all(&case.fixture.pool).await.unwrap();
        assert_eq!(ordinals, vec![0, 1, 2, 3]);
    }
}

#[tokio::test]
async fn small_settled_batch_review_receipt_returns_the_full_result() {
    batch_receipt::small_batch_receipt_returns_the_full_result().await;
}

#[tokio::test]
async fn large_settled_batch_review_receipt_is_bounded_on_every_route() {
    batch_receipt::large_batch_receipt_is_bounded_on_every_route().await;
}
