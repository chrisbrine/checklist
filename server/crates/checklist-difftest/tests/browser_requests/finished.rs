//! A signed verdict closes the gate. Its original evidence must remain readable.
use crate::fixtures::{PROJECT, sign_command};
use crate::setup::{Case, id, install_gate_artifact, receipt_body};
use crate::{
    net::{Http, body},
    reader,
};
use checklist_domain::{
    browser_selector,
    identity::{Audience, Digest, Permission},
};
use checklist_store_identity_service::assembly::AgentAction;
use checklist_store_runtime::identity::{AgentCommand, Mutation};
use reqwest::Method;
use serde_json::{Value, json};

const FILE: &str = "candidate-file";

async fn worker(case: &Case, method: &'static str, args: Value) -> Value {
    let f = &case.fixture;
    let token = &case.agents[0].access_token;
    let admission = f.service.mint(token, Audience::Agent).await.unwrap();
    let wire = admission.command_id.to_string();
    let command = AgentCommand {
        project: PROJECT,
        action: AgentAction {
            method,
            capability: method,
            role: "worker",
            permission: Permission::Write,
        },
        args: &args,
        mutation: Mutation {
            command_id: &wire,
            admission: Some(admission.proof()),
            signature: None,
        },
    };
    receipt_body(
        f.service
            .submit_worker_communication(token, command, Some(f.store.clone()))
            .await
            .unwrap(),
    )
}

async fn submit(case: &Case, task: &Value, digest: &Digest) -> Value {
    let attempt = case.claim(task, 0).await;
    let evidence =
        json!({"kind":"artifact","artifact_refs":[{"artifact_id":FILE,"sha256":digest}]});
    case.submit_evidence(&attempt, 0, evidence).await.unwrap()
}

async fn request(case: &Case, task: &Value, digest: &Digest, revise: bool) -> Value {
    let submitted = submit(case, task, digest).await;
    let review = case.selector(&submitted, "human_approval").await;
    let created = worker(
        case,
        "human_request_create",
        json!({
            "task_id":id(task),"title":"Approve the candidate","blocking":true,
            "target_attachment_id":FILE,"review_request_id":review["review_request_id"],
            "target_manifest_id":submitted["manifest_id"],
            "questions":[{"id":"approve","type":"approval","prompt":"Approve?"}]
        }),
    )
    .await;
    if !revise {
        return created;
    }
    let revised = worker(
        case,
        "human_request_revise",
        json!({"request_id":id(&created),
        "expected_revision":created["revision"],"patch":{"title":"Approve the exact candidate"}}),
    )
    .await;
    assert_eq!(revised["form_revision"], 2);
    revised
}

async fn answer(case: &Case, request: &Value, digest: &Digest, result: &str) {
    let f = &case.fixture;
    let revision = request["revision"].as_i64().unwrap();
    let method = "human_request_answer";
    let args = json!({"request_id":id(request),"expected_revision":revision,
        "target_sha256":digest,"answers":[{"question_id":"approve","result":result}],
        "explanation":"I checked the candidate."});
    let inspected = f
        .service
        .approval_attachment(&f.owner.access_token, PROJECT, id(request), revision)
        .await
        .unwrap();
    let signed = sign_command(f, method, Some(PROJECT), &args).await;
    let command = signed.command(method, Some(PROJECT), &args);
    let receipt = f
        .service
        .submit_owner_communication(&f.owner.access_token, command, f.store.clone(), inspected)
        .await
        .unwrap();
    assert_eq!(receipt_body(receipt)["state"], "answered");
}

struct Reads<'a> {
    http: &'a Http,
    reader: reader::Reader,
    url: String,
}

impl Reads<'_> {
    fn get(&self, suffix: &str) -> reqwest::RequestBuilder {
        self.http.browser_request(
            &self.http.gateway,
            Method::GET,
            &format!("{}{suffix}", self.url),
            &self.reader,
        )
    }

    async fn retained(&self, expected: &Value, status: &str) {
        let old = self.get("").send().await.unwrap();
        let more = body(self.get("?more=1")).await;
        let item = &more["data"]["item"];
        assert_eq!(item["summary"]["status"], status);
        assert_eq!(item["protected"], true);
        assert_eq!(item["actions"], json!([]));
        assert_eq!(item["files"][0]["kept"], true);
        assert_eq!(
            old.status(),
            200,
            "{status} extended target {}",
            item["target"]
        );
        assert_eq!(item["target"], *expected);
        let legacy: Value = serde_json::from_slice(&old.bytes().await.unwrap()).unwrap();
        assert_eq!(legacy["data"]["item"]["target"], *expected);
        assert_eq!(legacy["data"]["item"]["summary"]["status"], status);
    }

    async fn unavailable(&self) {
        assert_eq!(self.get("").send().await.unwrap().status(), 404);
        let extended = body(self.get("?more=1")).await;
        assert_eq!(extended["data"]["item"]["target"], Value::Null);
        assert_eq!(extended["data"]["item"]["actions"], json!([]));
    }
}

async fn candidate(case: &Case, digest: &Digest) -> Value {
    let f = &case.fixture;
    sqlx::query("UPDATE checklist.projects SET details=jsonb_build_object('policy',jsonb_build_object('required_gates',jsonb_build_array('human_approval'))) WHERE id=$1")
        .bind(PROJECT).execute(&f.pool).await.unwrap();
    let task = case.task("Approve the exact image").await;
    install_gate_artifact(case, &task, FILE, digest, "text/plain").await;
    task
}

async fn finished(result: &str) {
    let case = Case::new().await;
    let f = &case.fixture;
    let digest = Digest::hash(b"Synthetic immutable candidate");
    let task = candidate(&case, &digest).await;
    let request = request(&case, &task, &digest, result == "declined").await;
    let (http, _run) = Http::start(f).await;
    let project = browser_selector::encode(PROJECT).unwrap();
    let reads = Reads {
        http: &http,
        reader: reader::enroll_all(f).await,
        url: format!("/v1/projects/{project}/requests/{}", id(&request)),
    };
    let expected =
        json!({"attachment_id":FILE,"manifest_id":request["target_manifest_id"],"sha256":digest});
    reads.retained(&expected, "open").await;
    answer(&case, &request, &digest, result).await;
    reads.retained(&expected, "answered").await;
    if result == "changes_requested" {
        let newer = submit(&case, &task, &digest).await;
        assert_ne!(newer["manifest_id"], expected["manifest_id"]);
        reads.retained(&expected, "answered").await;
    }
    check_lost_original(&f.pool, &reads).await;
}

async fn check_lost_original(pool: &sqlx::PgPool, reads: &Reads<'_>) {
    sqlx::query("UPDATE checklist.attachments SET unlinked=true WHERE id=$1")
        .bind(FILE)
        .execute(pool)
        .await
        .unwrap();
    reads.unavailable().await;
    sqlx::query("UPDATE checklist.attachments SET unlinked=false,sha256=decode(repeat('cd',32),'hex') WHERE id=$1")
        .bind(FILE).execute(pool).await.unwrap();
    reads.unavailable().await;
}

#[checklist_test_pg::pg_test]
async fn approved() {
    finished("approved").await;
}

#[checklist_test_pg::pg_test]
async fn changes_requested_then_resubmitted() {
    finished("changes_requested").await;
}

#[checklist_test_pg::pg_test]
async fn declined_after_revision() {
    finished("declined").await;
}
