//! PostgreSQL 19 integration coverage for `review_context` and review `work_claim` `direction_cursor` refresh.

use super::identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding};
use checklist_domain::identity::{Audience, Digest, KeyPurpose, Origin, Permission};
use checklist_store_identity::Credentials;
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct CursorCase {
    fixture: Fixture,
    agents: Vec<Credentials>,
    client: Client,
    base: String,
    server: JoinHandle<()>,
}

impl Drop for CursorCase {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl CursorCase {
    async fn start() -> Self {
        let fixture = Fixture::new().await;
        let key = Key::new();
        let methods = [
            "task_context",
            "review_context",
            "work_claim",
            "work_submit",
            "review_record",
            "work_release",
        ];
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0]
            .capabilities
            .extend(methods.into_iter().map(str::to_owned));
        let target = key.target("review-cursor-machine", KeyPurpose::MachineAttestation);
        let machine = fixture.enroll_machine_target(&key, target, approval).await;
        let mut agents = Vec::new();
        for n in 0..3 {
            let mut binding = native_binding();
            binding.roles.insert("reviewer".into());
            binding
                .capabilities
                .extend(methods.into_iter().map(str::to_owned));
            binding.conversation = format!("review-cursor-conv-{n}");
            binding.native_installation = format!("review-cursor-inst-{n}");
            agents.push(fixture.agent(&key, &machine, &binding).await);
        }
        seed_project(&fixture).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = fixture
            .registry(Origin::parse("https://checklist.example").unwrap())
            .routers()
            .ordinary;
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        Self {
            fixture,
            agents,
            client,
            base,
            server,
        }
    }

    async fn create_submitted_task(&self, title: &str) -> SubmittedTask {
        let task_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
             VALUES ($1,$2,$2,1,'epic','queued',$3,'ready','question','{\"acceptance_revision\":1,\"acceptance\":[]}')",
        )
        .bind(PROJECT)
        .bind(&task_id)
        .bind(title)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        let claim_in = json!({"project_id":PROJECT,"task_id":task_id,"expected_revision":1});
        let claim = self.ok(0, "work_claim", claim_in).await;
        let ctx_in = json!({"project_id":PROJECT,"task_id":task_id});
        let ctx = self.read_agent(0, "task_context", ctx_in).await;
        let submit_in = json!({
            "project_id": PROJECT, "attempt_id": claim["id"], "claim_token": claim["claim_token"],
            "acceptance_revision": 1, "direction_cursor": ctx["direction_cursor"],
            "evidence_manifest": {"kind":"decision","decision":{"text":"Synthetic decision"}}
        });
        let submitted = self.ok(0, "work_submit", submit_in).await;
        SubmittedTask {
            task_id,
            manifest_id: submitted["manifest_id"].as_str().unwrap().to_owned(),
            review_request_id: submitted["review_request_ids"][0].as_str().unwrap().into(),
            revision: submitted["task"]["revision"].as_i64().unwrap(),
        }
    }

    async fn command(&self, agent: usize, method: &str, args: Value) -> (StatusCode, Value) {
        let token = &self.agents[agent].access_token;
        let admission = self
            .fixture
            .service
            .mint(token, Audience::Agent)
            .await
            .unwrap();
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        headers.insert(
            "checklist-command-id",
            admission.command_id.to_string().parse().unwrap(),
        );
        headers.insert(
            "checklist-command-admission",
            admission.proof().parse().unwrap(),
        );
        let response = self
            .client
            .post(format!("{}/v1/commands/{method}", self.base))
            .bearer_auth(token)
            .headers(headers)
            .body(args.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let raw = response.text().await.unwrap();
        (status, serde_json::from_str(&raw).unwrap())
    }

    async fn ok(&self, agent: usize, method: &str, args: Value) -> Value {
        let (status, body) = self.command(agent, method, args).await;
        assert_eq!(status, StatusCode::OK, "{method} failed: {body}");
        assert_eq!(body["command_outcome"], "succeeded", "{method}: {body}");
        body["data"].clone()
    }

    async fn refused(&self, agent: usize, method: &str, args: Value) -> String {
        let (_, body) = self.command(agent, method, args).await;
        assert_eq!(body["command_outcome"], "rejected", "{method}: {body}");
        body["error"]["code"].as_str().expect("code").to_owned()
    }

    async fn review_ctx(&self, agent: usize, submitted: &SubmittedTask) -> Value {
        self.read_agent(agent, "review_context", submitted.selector())
            .await
    }

    async fn read_agent(&self, agent: usize, method: &'static str, args: Value) -> Value {
        self.fixture
            .service
            .workflow_read(
                &self.agents[agent].access_token,
                Some(PROJECT),
                method,
                &args,
            )
            .await
            .unwrap()
    }

    async fn read_owner(&self, method: &'static str, args: Value) -> Value {
        self.fixture
            .service
            .workflow_read(
                &self.fixture.owner.access_token,
                Some(PROJECT),
                method,
                &args,
            )
            .await
            .unwrap()
    }

    async fn seed_reviewer_evidence(
        &self,
        agent: usize,
        submitted: &SubmittedTask,
        claim: &Value,
    ) -> Value {
        let object_id = Uuid::new_v4();
        let artifact_id = object_id.to_string();
        let digest = Digest::hash(b"cursor-test-reviewer-report");
        let issuer = &self.agents[agent].issuer_id;
        let details = json!({
            "author": issuer, "author_session_id": issuer, "origin": "worker",
            "evidence_class": "reviewer_report", "target_manifest_id": submitted.manifest_id,
            "review_attempt_id": claim["id"],
        });
        sqlx::query(
            "WITH obj AS (
                 INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
                     object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
                 VALUES($1,$1,$2,$3,'original',1,1,'fixture',$4,'review.md',27,$5,'available',
                     statement_timestamp(),statement_timestamp())
             ), att AS (
                 INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,
                     mode,availability,sha256,size,details)
                 VALUES($2,$4,1,$3,$4,'review.md','managed','available',$5,27,$6)
             )
             INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,
                 project_id,ticket_id,active)
             VALUES($1,'attachment',$4,'original',$2,$3,true)",
        )
        .bind(object_id)
        .bind(PROJECT)
        .bind(&submitted.task_id)
        .bind(&artifact_id)
        .bind(digest.as_bytes())
        .bind(details)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        json!({"artifact_id": artifact_id, "sha256": digest})
    }

    async fn set_brief(&self, brief: &str) {
        sqlx::query(
            "UPDATE checklist.projects
             SET details = details || jsonb_build_object('brief', $2::text)
             WHERE id = $1",
        )
        .bind(PROJECT)
        .bind(brief)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }
}

struct SubmittedTask {
    task_id: String,
    manifest_id: String,
    review_request_id: String,
    revision: i64,
}

impl SubmittedTask {
    fn selector(&self) -> Value {
        json!({
            "project_id": PROJECT, "task_id": self.task_id,
            "review_request_id": self.review_request_id,
            "target_manifest_id": self.manifest_id, "gate": "review",
        })
    }

    fn claim_args(&self) -> Value {
        let mut args = self.selector();
        args["expected_revision"] = json!(self.revision);
        args["phase"] = json!("review");
        args
    }

    fn pass_args(&self, claim: &Value, rctx: &Value, evidence: &Value, cursor: &Value) -> Value {
        let contract = &rctx["review_contract"];
        let mut args = self.selector();
        args["attempt_id"] = claim["id"].clone();
        args["claim_token"] = claim["claim_token"].clone();
        args["verdict"] = json!("pass");
        args["checks"] = json!([]);
        args["direction_cursor"] = cursor.clone();
        args["review_assessment"] = json!({
            "contract_sha256": contract["sha256"], "target_manifest_id": self.manifest_id,
            "acceptance": pass_rows(contract, "acceptance", evidence),
            "project_requirements": pass_rows(contract, "project_requirements", evidence),
            "evidence_refs": [evidence], "instruction_coverage": contract["project_instruction_refs"],
            "all_applicable_project_requirements_assessed": true, "additional_requirements": [],
        });
        args
    }
}

fn pass_rows(contract: &Value, key: &str, evidence: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for row in contract[key].as_array().unwrap() {
        out.push(json!({"requirement_id":row["id"],"result":"pass",
            "rationale":"Checked target decision.","evidence_refs":[evidence]}));
    }
    out
}

async fn seed_project(fixture: &Fixture) {
    let mut db = fixture.pool.begin().await.unwrap();
    for (idx, category) in ["queued", "active", "review", "blocked", "done"]
        .into_iter()
        .enumerate()
    {
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             VALUES ($1,$2,1,$2,$2,$3)",
        )
        .bind(PROJECT)
        .bind(category)
        .bind((idx + 1) as i32)
        .execute(&mut *db)
        .await
        .unwrap();
    }
    sqlx::query(
        "WITH ep AS (
             INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES ($1,'epic','ID-E1',1,'Cursor fixture')
         ), wf AS (
             INSERT INTO checklist.project_work_fences(project_id) VALUES ($1)
         )
         UPDATE checklist.projects
         SET agent_rule_changes = 'allowed',
             details = details || jsonb_build_object('brief', 'Require direction cursor on review')
         WHERE id = $1",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    db.commit().await.unwrap();
    fixture.store.prepare_event_window().await.unwrap();
}

fn assert_non_empty_str(value: &Value) {
    assert!(value.as_str().is_some_and(|s| !s.is_empty()));
}

fn assert_pass_completed(passed: &Value) {
    assert_eq!(passed["verdict"], "pass");
    assert_eq!(passed["completion"]["completed"], true);
}

async fn assert_cursor_reset(case: &CursorCase, agent: usize, method: &str, args: Value) {
    assert_eq!(case.refused(agent, method, args).await, "CURSOR_RESET");
}

pub(crate) async fn review_context_refreshes_direction_cursor_without_task_context() {
    let case = CursorCase::start().await;
    let submitted = case
        .create_submitted_task("Review context refreshes cursor")
        .await;
    let claim = case.ok(1, "work_claim", submitted.claim_args()).await;
    assert!(claim.get("direction_cursor").is_none());

    let rctx = case.review_ctx(1, &submitted).await;
    assert_non_empty_str(&rctx["direction_cursor"]);
    let evidence = case.seed_reviewer_evidence(1, &submitted, &claim).await;

    let foreign_ctx = case.review_ctx(2, &submitted).await;
    let foreign_args =
        submitted.pass_args(&claim, &rctx, &evidence, &foreign_ctx["direction_cursor"]);
    assert_cursor_reset(&case, 1, "review_record", foreign_args).await;

    let owner_ctx = case
        .read_owner("review_context", submitted.selector())
        .await;
    assert_non_empty_str(&owner_ctx["direction_cursor"]);

    case.set_brief("Updated project brief during review").await;
    let stale_args = submitted.pass_args(&claim, &rctx, &evidence, &rctx["direction_cursor"]);
    assert_cursor_reset(&case, 1, "review_record", stale_args).await;

    let refreshed = case.review_ctx(1, &submitted).await;
    let pass = submitted.pass_args(
        &claim,
        &refreshed,
        &evidence,
        &refreshed["direction_cursor"],
    );
    assert_pass_completed(&case.ok(1, "review_record", pass).await);
}

pub(crate) async fn review_work_claim_refreshes_verified_direction_cursor() {
    let case = CursorCase::start().await;
    let submitted = case
        .create_submitted_task("Review claim refreshes verified cursor")
        .await;
    let pre_ctx = case.review_ctx(1, &submitted).await;
    let stale_cursor = pre_ctx["direction_cursor"].clone();
    case.set_brief("Brief changed before review claim").await;

    let mut stale_claim = submitted.claim_args();
    stale_claim["direction_cursor"] = stale_cursor;
    assert_cursor_reset(&case, 1, "work_claim", stale_claim).await;

    let fresh_pre = case.review_ctx(1, &submitted).await;
    let mut claim_args = submitted.claim_args();
    claim_args["direction_cursor"] = fresh_pre["direction_cursor"].clone();
    let claim = case.ok(1, "work_claim", claim_args).await;
    assert_non_empty_str(&claim["direction_cursor"]);
    assert_ne!(claim["direction_cursor"], fresh_pre["direction_cursor"]);

    let evidence = case.seed_reviewer_evidence(1, &submitted, &claim).await;
    let post_ctx = case.review_ctx(1, &submitted).await;
    let pass = submitted.pass_args(&claim, &post_ctx, &evidence, &claim["direction_cursor"]);
    assert_pass_completed(&case.ok(1, "review_record", pass).await);
}
