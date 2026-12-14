//! Shared PostgreSQL 19 harness for CL-632 `task_context` eligibility tests.

use super::*;
use checklist_domain::identity::{Digest, FULL_AGENT_CAPABILITY, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use identity_fixture::{Key, machine_approval, native_binding};
use uuid::Uuid;

pub(super) struct EligibilityHarness {
    pub(super) fixture: Fixture,
    pub(super) client: Client,
    pub(super) url: Url,
    server: tokio::task::JoinHandle<()>,
    pub(super) worker_a: Credentials,
    pub(super) worker_b: Credentials,
    pub(super) reviewer_only: Credentials,
    pub(super) read_only: Credentials,
}

impl Drop for EligibilityHarness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl EligibilityHarness {
    pub(super) async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        seed_project_statuses(&fixture).await;
        let (worker_a, worker_b, reviewer_only, read_only) = enroll_agents(&fixture).await;
        let registry = fixture.registry(Origin::parse("https://identity.example").unwrap());
        let routers = registry.routers();
        let raw_cap = checklist_api_registry::registry::BOUNDED_RAW_BYTES;
        let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(raw_cap));
        let router = registry.protect_mcp(routers.mcp).merge(routers.ordinary);
        let (client, url, server) = serve_router(router.layer(axum::Extension(sem))).await;
        Self {
            fixture,
            client,
            url,
            server,
            worker_a,
            worker_b,
            reviewer_only,
            read_only,
        }
    }

    pub(super) async fn context(&self, caller: &Credentials, task: &str, detail: &str) -> Value {
        let before = self.attempt_count().await;
        let mut url = self.url.join("v1/queries/task_context").unwrap();
        url.query_pairs_mut()
            .append_pair("project_id", PROJECT)
            .append_pair("task_id", task)
            .append_pair("detail_level", detail);
        let req = self.client.get(url).bearer_auth(&caller.access_token);
        let response = req.send().await.unwrap();
        let (status, text) = (response.status(), response.text().await.unwrap());
        assert_eq!(status, StatusCode::OK, "task_context failed: {text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            self.attempt_count().await,
            before,
            "task_context must never acquire a claim"
        );
        body["data"].clone()
    }

    pub(super) async fn call(
        &self,
        caller: &Credentials,
        method: &str,
        args: &Value,
    ) -> (StatusCode, Value) {
        let admit_url = self.url.join("v1/command-admissions").unwrap();
        let req = self
            .client
            .post(admit_url)
            .bearer_auth(&caller.access_token);
        let minted = req.send().await.unwrap();
        assert_eq!(minted.status(), StatusCode::OK);
        let minted: Value = serde_json::from_str(&minted.text().await.unwrap()).unwrap();
        let response = self
            .client
            .post(self.url.join(&format!("v1/commands/{method}")).unwrap())
            .bearer_auth(&caller.access_token)
            .header(
                "checklist-command-id",
                minted["command_id"].as_str().unwrap(),
            )
            .header(
                "checklist-command-admission",
                minted["command_admission"].as_str().unwrap(),
            )
            .header("content-type", "application/json")
            .body(args.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        (status, body)
    }

    pub(super) async fn ok(&self, caller: &Credentials, method: &str, args: &Value) -> Value {
        let (status, body) = self.call(caller, method, args).await;
        assert_eq!(status, StatusCode::OK, "{method}: {body}");
        body["data"].clone()
    }

    pub(super) async fn error_code(
        &self,
        caller: &Credentials,
        method: &str,
        args: &Value,
    ) -> String {
        let (status, body) = self.call(caller, method, args).await;
        assert!(status.is_client_error(), "{method}: {status} {body}");
        body["error"]["code"]
            .as_str()
            .expect("error code")
            .to_owned()
    }

    pub(super) async fn create_ticket(
        &self,
        status_id: &str,
        readiness: &str,
        brief: &str,
    ) -> String {
        self.create_ticket_kind(status_id, readiness, brief, "work")
            .await
    }

    pub(super) async fn create_ticket_kind(
        &self,
        status_id: &str,
        readiness: &str,
        brief: &str,
        kind: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.tickets
              (project_id,id,key,revision,epic_id,status_id,title,brief,kind,readiness,priority)
             VALUES($1,$2,$2,1,'epic',$3,'Ticket',$4,$5,$6,'normal')",
        )
        .bind(PROJECT)
        .bind(&id)
        .bind(status_id)
        .bind(brief)
        .bind(kind)
        .bind(readiness)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        id
    }

    pub(super) async fn seed_open_manifest_and_review(&self, task: &str, author: &str) -> String {
        let manifest_id = Uuid::new_v4().to_string();
        let decision = "Synthetic decision evidence";
        let evidence = json!({
            "kind": "decision",
            "artifact_refs": [],
            "acceptance_evidence": [],
            "decision": {"text": decision, "sha256": Digest::hash(decision.as_bytes())},
        });
        let digest = Digest::canonical(&evidence).unwrap();
        sqlx::query(
            "INSERT INTO checklist.manifests
              (project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
             VALUES($1,$2,1,$3,$4,1,clock_timestamp(),$5)",
        )
        .bind(PROJECT)
        .bind(&manifest_id)
        .bind(task)
        .bind(digest.as_bytes())
        .bind(json!({
            "evidence": evidence,
            "required_gates": ["review"],
            "author_principal": author,
            "author_session_id": author,
        }))
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        self.attach_manifest_and_queue_review(task, &manifest_id)
            .await
    }

    pub(super) async fn attach_manifest_and_queue_review(
        &self,
        task: &str,
        manifest_id: &str,
    ) -> String {
        let request_id = Uuid::new_v4().to_string();
        sqlx::query(
            "UPDATE checklist.tickets SET current_manifest_id=$3 WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(task)
        .bind(manifest_id)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.review_requests
              (project_id,id,revision,task_id,manifest_id,gate,state,created_at)
             VALUES($1,$2,1,$3,$4,'review','queued',clock_timestamp())",
        )
        .bind(PROJECT)
        .bind(&request_id)
        .bind(task)
        .bind(manifest_id)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        request_id
    }

    pub(super) async fn seed_source_execution(
        &self,
        task: &str,
        attempt_id: &str,
        state: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.workflow_records
              (project_id,id,task_id,family,revision,parent_id,state,created_at,details)
             VALUES($1,$2,$3,'source_execution',1,$4,$5,clock_timestamp(),'{}')",
        )
        .bind(PROJECT)
        .bind(&id)
        .bind(task)
        .bind(attempt_id)
        .bind(state)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        id
    }

    pub(super) async fn link_original_attachment_object(
        &self,
        obj_id: Uuid,
        att_id: &str,
        task: &str,
    ) {
        sqlx::query(
            "INSERT INTO checklist.object_references
              (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
             VALUES($1,'attachment',$2,'original',$3,$4,true)",
        )
        .bind(obj_id)
        .bind(att_id)
        .bind(PROJECT)
        .bind(task)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    async fn attempt_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.attempts WHERE project_id=$1")
            .bind(PROJECT)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }
}

pub(super) fn find_action<'a>(context: &'a Value, action: &str) -> &'a Value {
    context["allowed_actions"]
        .as_array()
        .expect("allowed_actions array")
        .iter()
        .find(|item| item["action"] == action)
        .unwrap_or_else(|| panic!("missing action {action} in {context}"))
}

pub(super) fn has_action(context: &Value, action: &str) -> bool {
    context["allowed_actions"]
        .as_array()
        .is_some_and(|list| list.iter().any(|item| item["action"] == action))
}

pub(super) fn assert_role_action(ctx: &Value, role: &str, action: &str) {
    assert_eq!(
        (&ctx["next_responsible_role"], &ctx["next_action"]),
        (&json!(role), &json!(action)),
        "unexpected eligibility in {ctx}"
    );
}

pub(super) fn assert_empty_actions(ctx: &Value, role: &str, action: &str) {
    assert_eq!(
        (
            &ctx["next_responsible_role"],
            &ctx["next_action"],
            &ctx["allowed_actions"]
        ),
        (&json!(role), &json!(action), &json!([])),
        "unexpected eligibility in {ctx}"
    );
}

async fn seed_project_statuses(fixture: &Fixture) {
    sqlx::query(
        "UPDATE checklist.projects SET agent_rule_changes='allowed',
         details=details || jsonb_build_object('policy', jsonb_build_object(
            'allowed_providers', jsonb_build_array('codex','claude'),
            'allow_human_decision_evidence', true,
            'required_gates', jsonb_build_array('review'),
            'release_set_holds', true))
         WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Work')",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    for (id, name, category, order) in [
        ("queued", "Queued", "queued", 1i64),
        ("active", "Active", "active", 2),
        ("review", "Review", "review", 3),
        ("blocked", "Blocked", "blocked", 4),
        ("parked", "Parked", "parked", 5),
        ("done", "Done", "done", 6),
        ("canceled", "Canceled", "canceled", 7),
    ] {
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             VALUES($1,$2,1,$3,$4,$5)",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(name)
        .bind(category)
        .bind(order)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
}

async fn enroll_agents(fixture: &Fixture) -> (Credentials, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("elig-write-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    binding.conversation = "elig-worker-a".into();
    let worker_a = fixture.agent(&key, &machine, &binding).await;
    binding.conversation = "elig-worker-b".into();
    let worker_b = fixture.agent(&key, &machine, &binding).await;
    binding.roles = ["worker".to_owned()].into();
    binding.capabilities = ["task_context".to_owned()].into();
    binding.conversation = "elig-view-only".into();
    let read_only = fixture.agent(&key, &machine, &binding).await;

    let rev_key = Key::new();
    let mut rev_approval = machine_approval(Permission::Write);
    rev_approval.workspaces[0].id = "elig-rev-ws".into();
    rev_approval.workspaces[0].root_ref = "file:///elig-rev".into();
    rev_approval.workspaces[0].capabilities =
        ["task_context".to_owned(), "work_claim".to_owned()].into();
    let rev_machine = fixture
        .enroll_machine_target(
            &rev_key,
            rev_key.target("elig-rev-machine", KeyPurpose::MachineAttestation),
            rev_approval,
        )
        .await;
    let mut rev_binding = native_binding();
    rev_binding.workspace_id = "elig-rev-ws".into();
    rev_binding.root_ref = "file:///elig-rev".into();
    rev_binding.roles = ["reviewer".to_owned()].into();
    rev_binding.capabilities = ["task_context".to_owned(), "work_claim".to_owned()].into();
    rev_binding.conversation = "elig-reviewer-only".into();
    let reviewer_only = fixture.agent(&rev_key, &rev_machine, &rev_binding).await;
    (worker_a, worker_b, reviewer_only, read_only)
}
