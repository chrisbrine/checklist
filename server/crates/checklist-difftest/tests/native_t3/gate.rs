use crate::identity_fixture::{
    Fixture, Key, MACHINE_ID, PROJECT, Signed, machine_approval, native_binding, pair, sign_command,
};
use axum::{
    Json,
    http::{Extensions, StatusCode},
    response::{IntoResponse, Response},
};
use checklist_api::agents::t3::{LEASE_PATH, OBSERVATIONS_PATH, router};
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose, KeyPurpose, Origin, Permission,
};
use checklist_store::{
    admission::{CommandOutcome, ReceiptBody, ReceiptOutcome, RemovalScope, TransactionWork},
    agents::t3::{ApprovedBinding, Binding, METHOD, T3, ticket_hint},
    identity::{Credentials, OwnerCommand},
    projects::ReadError,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

const TASK: &str = "synthetic-t3-ticket";
const SITE: &str = "https://t3.synthetic.invalid";

struct Harness {
    fixture: Fixture,
    machine: Credentials,
    t3: T3,
    approval: ApprovedBinding,
    client: reqwest::Client,
    loopback: String,
    listener: JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

impl Harness {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        let key = Key::new();
        let target = key.target(MACHINE_ID, KeyPurpose::MachineAttestation);
        let approval = machine_approval(Permission::Write);
        let purpose = EnrollmentPurpose::MachineEnroll;
        let args = json!({"purpose":purpose,"target":target,"machine":approval});
        let signed =
            sign_command(&fixture, "POST /v1/auth/machines/enrollments", None, &args).await;
        let (_, approved) = fixture
            .service
            .approve_enrollment(
                &fixture.owner.access_token,
                signed.mutation(),
                target,
                Some(approval),
                purpose,
            )
            .await
            .expect("synthetic approval");
        let machine = pair(
            &fixture.service,
            Audience::Machine,
            &approved.expect("machine approval"),
            &key,
        )
        .await;
        let original = native_binding();
        let approval = ApprovedBinding {
            workspace_id: original.workspace_id,
            binding: Binding {
                machine_id: MACHINE_ID.to_owned(),
                t3_project_id: "t3-project".to_owned(),
                environment_id: "t3-environment".to_owned(),
                workspace_identity: original.root_fingerprint,
                provider: "codex".to_owned(),
                provider_instance_id: "codex-instance".to_owned(),
                model: "test-model".to_owned(),
            },
            t3_project_label: "Synthetic T3 project".to_owned(),
        };
        for (id, category) in [("active", "active"), ("done", "done")] {
            sqlx::query(
                "INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
                 VALUES ($1,$2,1,$2,$3,1)",
            )
            .bind(PROJECT)
            .bind(id)
            .bind(category)
            .execute(&fixture.pool)
            .await
            .expect("fixture statuses");
        }
        sqlx::query(
            "INSERT INTO checklist.epics (project_id,id,key,revision,name)
             VALUES ($1,'epic','ID-E1',1,'Synthetic epic')",
        )
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .expect("fixture epic");
        sqlx::query(
            "INSERT INTO checklist.tickets
                (project_id,id,key,revision,title,epic_id,status_id,readiness,assigned_owner)
             VALUES ($1,$2,'ID-1',1,'Synthetic T3 test ticket','epic','active','ready',true)",
        )
        .bind(PROJECT)
        .bind(TASK)
        .execute(&fixture.pool)
        .await
        .expect("fixture ticket");
        let t3 = T3::new(fixture.service.clone(), Some(site()));
        t3.approve_binding(&fixture.operator, PROJECT, &approval)
            .await
            .expect("restricted binding");
        let socket = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("disposable local API");
        let loopback = format!("http://{}", socket.local_addr().expect("test API address"));
        let routes = router(t3.clone(), project_response);
        let listener = tokio::spawn(async move {
            axum::serve(socket, routes).await.expect("test API");
        });
        Self {
            fixture,
            machine,
            t3,
            approval,
            loopback,
            listener,
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .expect("bounded loopback client"),
        }
    }

    async fn approval_row(&self) -> (String, i64, Value) {
        sqlx::query_as(
            "SELECT id::text,revision::bigint,details::jsonb FROM checklist.internal_receipts
             WHERE project_id=$1 AND family='t3_approved_binding'",
        )
        .bind(PROJECT)
        .fetch_one(&self.fixture.pool)
        .await
        .expect("approved binding")
    }

    async fn signed(&self) -> (Value, Signed) {
        let (id, revision, _) = self.approval_row().await;
        let binding = &self.approval.binding;
        let args = json!({
            "task_id":TASK,"expected_revision":1,"machine_id":binding.machine_id,
            "t3_project_id":binding.t3_project_id,"binding_digest":binding.digest().expect("digest"),
            "approval_receipt":Digest::canonical(&(id, revision.to_string())).expect("approval receipt")
        });
        let signed = sign_command(&self.fixture, METHOD, Some(PROJECT), &args).await;
        (args, signed)
    }

    async fn assert_start_unavailable(&self, args: &Value, signed: &Signed) {
        let result = self
            .t3
            .start(
                &self.fixture.owner.access_token,
                PROJECT,
                args,
                signed.mutation(),
            )
            .await;
        assert!(
            matches!(result, Err(ReadError::Rule("T3_START_UNAVAILABLE", _))),
            "{result:?}"
        );
    }

    async fn admission_state(&self) -> (i64, i64, i64, i64, i64, i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM checklist.commands),
                    (SELECT count(*) FROM checklist.owner_proofs),
                    (SELECT count(*) FROM checklist.auth_challenges WHERE used_at IS NOT NULL),
                    (SELECT count(*) FROM checklist.operations),
                    (SELECT count(*) FROM checklist.worker_jobs),
                    (SELECT count(*) FROM checklist.internal_receipts),
                    (SELECT count(*) FROM checklist.events)",
        )
        .fetch_one(&self.fixture.pool)
        .await
        .expect("admission state")
    }

    async fn hint(&self) -> Value {
        let mut db = self.fixture.pool.acquire().await.expect("fixture lease");
        ticket_hint(&mut db, Some(&site()), PROJECT, TASK)
            .await
            .expect("projection")
    }

    async fn post(&self, path: &str, bearer: &str, body: &Value) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.loopback))
            .bearer_auth(bearer)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(body).expect("fixture request"))
            .send()
            .await
            .expect("bounded machine route");
        assert_eq!(response.headers()["cache-control"], "no-store");
        let status = response.status();
        let body = response.bytes().await.expect("fixture response");
        (
            status,
            serde_json::from_slice(&body).expect("wire envelope"),
        )
    }

    async fn lease(&self) -> Value {
        let (status, body) = self
            .post(
                LEASE_PATH,
                &self.machine.access_token,
                &json!({"kind":METHOD}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["data"]["jobs"].clone()
    }

    async fn observe(&self, job: &Value, kind: &str, fields: Value) -> (StatusCode, Value) {
        let mut body = fields;
        body["kind"] = json!(kind);
        body["binding_digest"] = job["binding_digest"].clone();
        body["lease"] = json!({
            "operation_id":job["operation_id"],"job_id":job["job_id"],"lease_owner":job["lease_owner"],
            "lease_epoch":job["lease_epoch"],"machine_generation":job["machine_generation"],
        });
        self.post(OBSERVATIONS_PATH, &self.machine.access_token, &body)
            .await
    }

    async fn retained_prepermit_lease(&self) -> Value {
        let (_, approval_revision, approval) = self.approval_row().await;
        let (args, signed) = self.signed().await;
        let mutation = signed.mutation();
        let intent = json!({
            "task_id":TASK, "expected_revision":1, "binding":approval["binding"],
            "binding_digest":args["binding_digest"], "approval_revision":approval_revision,
            "machine_generation":approval["machine_generation"],
            "machine_grant_generation":approval["machine_grant_generation"],
            "workspace_id":self.approval.workspace_id, "workspace_revision":approval["workspace_revision"],
        });
        let receipt = self
            .fixture
            .service
            .submit_owner(
                &self.fixture.owner.access_token,
                OwnerCommand {
                    method: METHOD,
                    project: Some(PROJECT),
                    command_id: mutation.command_id,
                    admission: mutation.admission,
                    signature: mutation.signature,
                    args: &args,
                    legacy_digest: None,
                    removal_scope: RemovalScope::Project,
                    removes_content: false,
                },
                move |_, _| {
                    let intent = ReceiptBody::Inline(intent.clone());
                    Box::pin(async { Ok(TransactionWork::new(CommandOutcome::Queue { intent })) })
                },
            )
            .await
            .expect("seed a pre-release operation using the shared journal");
        let ReceiptOutcome::Operation(operation) = receipt.outcome else {
            panic!("fixture did not queue a historical operation");
        };
        let owner = Uuid::new_v4();
        let job: Uuid = sqlx::query_scalar(
            "UPDATE checklist.worker_jobs
             SET state='leased',attempt_count=4,lease_epoch=4,lease_owner=$2,
                 lease_until=clock_timestamp()+interval '30 seconds'
             WHERE kind='operation' AND target_id=$1 RETURNING id",
        )
        .bind(operation.id.to_string())
        .bind(owner)
        .fetch_one(&self.fixture.pool)
        .await
        .expect("fixture final lease");
        sqlx::query("UPDATE checklist.operations SET state='running',started_at=clock_timestamp() WHERE id=$1")
            .bind(operation.id)
            .execute(&self.fixture.pool)
            .await
            .expect("fixture running marker");
        json!({
            "operation_id":operation.id,"job_id":job,"lease_owner":owner,"lease_epoch":"4",
            "machine_generation":approval["machine_generation"].to_string(),
            "binding_digest":args["binding_digest"],
        })
    }

    async fn ticket_values(&self) -> (i64, Option<String>, Option<String>, bool, i64) {
        sqlx::query_as(
            "SELECT revision::bigint,assigned_session_id::text,active_attempt_id::text,assigned_owner,
                 (SELECT count(*) FROM checklist.triage_memberships m WHERE m.project_id=t.project_id AND m.task_id=t.id)
             FROM checklist.tickets t WHERE project_id=$1 AND id=$2",
        ).bind(PROJECT).bind(TASK).fetch_one(&self.fixture.pool).await.expect("ticket state")
    }

    async fn expire(&self, job: &Value) {
        sqlx::query(
            "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second'
                     WHERE id=$1::text::uuid",
        )
        .bind(job["job_id"].as_str().unwrap())
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }
}

fn site() -> Origin {
    Origin::parse(SITE).expect("synthetic canonical origin")
}

fn project_response(_: &Extensions, body: &Value) -> Response {
    Json(body.clone()).into_response()
}

#[tokio::test]
async fn signed_start_is_unavailable_without_admission_or_a_job() {
    let h = Harness::new().await;
    let (args, signed) = h.signed().await;
    let before = h.admission_state().await;
    let ticket = h.ticket_values().await;
    let hint = h.hint().await;
    assert_eq!(hint["approved_origin"], SITE);
    assert!(hint["start_preview"].is_null());
    for _ in 0..2 {
        h.assert_start_unavailable(&args, &signed).await;
    }
    assert_eq!(h.lease().await, json!([]));
    assert_eq!(h.admission_state().await, before);
    assert_eq!(h.ticket_values().await, ticket);
}

#[tokio::test]
async fn retained_final_lease_cannot_release_a_permit_or_make_a_fresh_start_pending() {
    let h = Harness::new().await;
    let job = h.retained_prepermit_lease().await;
    let before = h.admission_state().await;
    let (status, body) = h
        .observe(&job, "t3_thread_start_authorize", json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["data"],
        json!({"state":"refused", "code":"T3_START_UNAVAILABLE"})
    );
    let (status, body) = h
        .observe(
            &job,
            "t3_thread_start_result",
            json!({"outcome":{"state":"refused","reason":"target_changed"}}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "EFFECT_REQUIRES_RECONCILIATION");
    h.expire(&job).await;
    h.fixture
        .store
        .restart_http_operations()
        .await
        .expect("fixture startup");
    assert_eq!(h.lease().await, json!([]));
    let state: (String, i64, i32) = sqlx::query_as(
        "SELECT state,lease_epoch,attempt_count FROM checklist.worker_jobs WHERE id::text=$1",
    )
    .bind(job["job_id"].as_str().expect("job ID"))
    .fetch_one(&h.fixture.pool)
    .await
    .expect("retained job");
    assert_eq!(state, ("leased".to_owned(), 4, 4));
    let (args, signed) = h.signed().await;
    h.assert_start_unavailable(&args, &signed).await;
    assert_eq!(h.admission_state().await, before);
}

#[tokio::test]
async fn ticket_has_no_open_link_with_a_matching_launch_receipt() {
    let h = Harness::new().await;
    let ticket = h.ticket_values().await;
    assert!(h.hint().await["verified_thread"].is_null());
    let (_, _, approval) = h.approval_row().await;
    let evidence = json!({
        "binding_digest":h.approval.binding.digest().expect("binding digest"),
        "machine_generation":approval["machine_generation"].to_string(),
        "environment_id":h.approval.binding.environment_id,
        "thread_id":"launched-thread",
    });
    sqlx::query(
        "INSERT INTO checklist.internal_receipts
         (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES ($1,$2,'t3_verified_thread',1,$3,'verified',clock_timestamp(),$4)",
    )
    .bind(format!("t3-thread:{}", Uuid::new_v4()))
    .bind(PROJECT)
    .bind(TASK)
    .bind(&evidence)
    .execute(&h.fixture.pool)
    .await
    .expect("fixture launch-derived receipt");
    let hint = h.hint().await;
    assert_eq!(hint["approved_origin"], SITE);
    assert!(hint["start_preview"].is_null());
    assert!(hint["verified_thread"].is_null());
    assert_eq!(h.ticket_values().await, ticket);
}
