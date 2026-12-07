//! Signed owner policy acknowledgement and release of retained owner review claims.
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "owner_attempt_policy/recovery.rs"]
mod recovery;

use axum::{Json, http::StatusCode, response::IntoResponse};
use checklist_api_registry::registry::{Config, Registry};
use checklist_domain::identity::{Digest, Origin, encode_secret};
use identity_fixture::{
    Fixture, OTHER_PROJECT, OWNER_PRINCIPAL, PROJECT, RECOVERY_TEST_KEY, sign_command,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinHandle,
};

const WORK: &str = "owner-work";
const REVIEW: &str = "prior-owner-review";
const ACK: &str = "policy_acknowledge";
const RELEASE: &str = "work_release";
const CHANGE_REASON: &str = "Acknowledge the checkpointed workflow";

#[tokio::test]
async fn active_owner_policy_acknowledges_exact_checkpointed_policy() {
    let scenario = Scenario::new().await;
    let claim = scenario.start_work().await;
    let pending = scenario.checkpoint_for_new_policy(&claim).await;
    let ack = ok(scenario.post(PROJECT, ACK, pending).await);
    assert_eq!(ack["task"]["id"], WORK);
    assert_eq!(ack["attempt"]["id"], claim["id"]);
    assert_eq!(ack["attempt"]["policy_revision"], 2);
    assert_eq!(ack["attempt"]["state"], "active");
    assert!(ack["attempt"].get("claim_token").is_none());
    let event: (bool, Value) = sqlx::query_as(
        "SELECT owner_proof_id IS NOT NULL,payload FROM checklist.events
         WHERE project_id=$1 AND entity_id=$2 AND kind='policy_acknowledged'",
    )
    .bind(PROJECT)
    .bind(WORK)
    .fetch_one(&scenario.fixture.pool)
    .await
    .unwrap();
    assert!(event.0);
    assert_eq!(event.1["attempt_id"], claim["id"]);
    assert_eq!(ack["task"]["pending_policy_revision"], Value::Null);
    assert_eq!(ack["task"]["completion_policy_revision"], 2);
}

#[tokio::test]
async fn active_owner_policy_refuses_foreign_stale_or_uncheckpointed_attempts() {
    let scenario = Scenario::new().await;
    let claim = scenario.start_work().await;
    scenario.apply_new_policy().await;
    let args = scenario.ack_observation(&claim).await;
    refused(
        scenario.post(OTHER_PROJECT, ACK, args.clone()).await,
        "STALE_CLAIM",
    );
    for (field, value, code) in [
        ("task_id", json!("different-task"), "STALE_CLAIM"),
        ("attempt_id", json!("stale-attempt"), "STALE_CLAIM"),
        ("claim_token", json!("0".repeat(64)), "STALE_CLAIM"),
        ("expected_revision", json!(100), "REVISION_CONFLICT"),
        ("expected_attempt_revision", json!(100), "REVISION_CONFLICT"),
        ("policy_revision", json!(1), "POLICY_CHANGED"),
    ] {
        let mut stale = args.clone();
        stale[field] = value;
        refused(scenario.post(PROJECT, ACK, stale).await, code);
    }
    let inactive_shape = json!({"task_id":WORK,"expected_revision":args["expected_revision"],
        "reason":CHANGE_REASON});
    refused(
        scenario.post(PROJECT, ACK, inactive_shape).await,
        "CLAIM_CONFLICT",
    );
    refused(
        scenario.post(PROJECT, ACK, args.clone()).await,
        "CHECKPOINT_REQUIRED",
    );
    let unchanged = scenario.ack_observation(&claim).await;
    for revision in ["expected_revision", "expected_attempt_revision"] {
        assert_eq!(args[revision], unchanged[revision]);
    }
    let args = scenario.save_checkpoint(&claim).await;
    attach_incompatible_manifest(&scenario).await;
    refused(scenario.post(PROJECT, ACK, args).await, "POLICY_DENIED");
    assert_pending(&scenario, &claim).await;
}

#[tokio::test]
async fn signed_inactive_owner_policy_remains_compatible() {
    let scenario = Scenario::new().await;
    let claim = scenario.start_work().await;
    scenario.apply_new_policy().await;
    let released = ok(scenario
        .post(
            PROJECT,
            RELEASE,
            json!({
                "task_id":WORK,"attempt_id":claim["id"],"claim_token":claim["claim_token"],
                "continuation":"queue","reason":"Return work before acknowledging the ticket policy"
            }),
        )
        .await);
    let ack = ok(scenario
        .post(
            PROJECT,
            ACK,
            json!({
                "task_id":WORK,"expected_revision":released["revision"],"reason":CHANGE_REASON
            }),
        )
        .await);
    assert_eq!(ack["task"]["completion_policy_revision"], 2);
    assert_eq!(ack["task"]["active_attempt_id"], Value::Null);
    assert!(ack.get("attempt").is_none());
}

#[tokio::test]
async fn owner_releases_only_the_exact_prior_review_claim() {
    let scenario = Scenario::new().await;
    let args = scenario.prior_review().await;
    assert_release_refusals(&scenario, &args).await;
    let released = ok(scenario.post(PROJECT, RELEASE, args.clone()).await);
    assert_eq!(released["id"], REVIEW);
    assert_eq!(released["active_attempt_id"], Value::Null);
    assert_eq!(released["status_category"], "review");
    assert_review_returned(&scenario).await;
    refused(scenario.post(PROJECT, RELEASE, args).await, "STALE_CLAIM");

    let take = json!({"task_id":REVIEW,"phase":"review","expected_revision":released["revision"],
        "review_request_id":"request","target_manifest_id":"published","gate":"review"});
    refused(
        scenario.post(PROJECT, "work_claim", take).await,
        "REVIEW_INDEPENDENCE",
    );
    assert_review_returned(&scenario).await;
}

async fn assert_release_refusals(scenario: &Scenario, args: &Value) {
    refused(
        scenario.post(OTHER_PROJECT, RELEASE, args.clone()).await,
        "NOT_FOUND",
    );
    for (field, value) in [
        ("task_id", json!(WORK)),
        ("claim_token", json!("0".repeat(64))),
    ] {
        let mut wrong = args.clone();
        wrong[field] = value;
        refused(scenario.post(PROJECT, RELEASE, wrong).await, "STALE_CLAIM");
    }
    set_review_holder(scenario, Some("other-review-session"), Some(1)).await;
    refused(
        scenario.post(PROJECT, RELEASE, args.clone()).await,
        "STALE_CLAIM",
    );
    set_review_holder(scenario, None, None).await;
}

async fn set_review_holder(scenario: &Scenario, session: Option<&str>, generation: Option<i64>) {
    sqlx::query(
        "UPDATE checklist.attempts SET session_id=$2,authorization_generation=$3
                 WHERE project_id=$1 AND id='prior-review-attempt'",
    )
    .bind(PROJECT)
    .bind(session)
    .bind(generation)
    .execute(&scenario.fixture.pool)
    .await
    .unwrap();
}

async fn assert_review_returned(scenario: &Scenario) {
    let status: (String, String, bool, i64) = sqlx::query_as(
        "SELECT a.state,r.state,t.active_attempt_id IS NULL,
           (SELECT count(*) FROM checklist.reviews v WHERE v.project_id=t.project_id AND v.task_id=t.id)
         FROM checklist.attempts a JOIN checklist.tickets t ON (t.project_id,t.id)=(a.project_id,a.task_id)
         JOIN checklist.review_requests r ON (r.project_id,r.id)=(a.project_id,a.review_request_id)
         WHERE a.project_id=$1 AND a.id='prior-review-attempt'",
    )
    .bind(PROJECT).fetch_one(&scenario.fixture.pool).await.unwrap();
    assert_eq!(
        status,
        ("released".to_owned(), "queued".to_owned(), true, 0)
    );
}

async fn assert_pending(scenario: &Scenario, claim: &Value) {
    let pending: (i64, i64, i64) = sqlx::query_as(
        "SELECT (a.details->>'pending_policy_revision')::bigint,
                (t.details->>'pending_policy_revision')::bigint,
                (SELECT count(*) FROM checklist.events WHERE project_id=$1 AND kind='policy_acknowledged')
         FROM checklist.attempts a JOIN checklist.tickets t ON (t.project_id,t.id)=(a.project_id,a.task_id)
         WHERE a.project_id=$1 AND a.id=$2",
    ).bind(PROJECT).bind(claim["id"].as_str().unwrap())
      .fetch_one(&scenario.fixture.pool).await.unwrap();
    assert_eq!(pending, (2, 2, 0));
}

async fn attach_incompatible_manifest(scenario: &Scenario) {
    let mut db = scenario.fixture.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
         VALUES($1,'prior-submission',1,$2,sha256('prior-evidence'::bytea),1,
           statement_timestamp(),$3)",
    ).bind(PROJECT).bind(WORK).bind(json!({"policy_snapshot":{}})).execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET current_manifest_id='prior-submission' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(WORK).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
}

fn ok((status, body): (StatusCode, Value)) -> Value {
    assert_eq!(status, StatusCode::OK, "command failed: {}", body["error"]);
    body["data"].clone()
}

fn refused((status, body): (StatusCode, Value), code: &str) {
    assert!(status.is_client_error(), "unexpected status {status}");
    assert_eq!(body["error"]["code"], code);
}

struct Scenario {
    fixture: Fixture,
    origin: String,
    task: JoinHandle<()>,
    client: reqwest::Client,
}

impl Drop for Scenario {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Scenario {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let mut db = fixture.pool.begin().await.unwrap();
        seed_tickets(&mut db).await;
        db.commit().await.unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let router = registry(&fixture).routers().ordinary;
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            fixture,
            origin,
            task,
            client,
        }
    }

    async fn post(&self, project: &str, method: &str, mut args: Value) -> (StatusCode, Value) {
        let signed = sign_command(&self.fixture, method, Some(project), &args).await;
        let mutation = signed.mutation();
        args["project_id"] = json!(project);
        let response = self
            .client
            .post(format!("{}/v1/commands/{method}", self.origin))
            .bearer_auth(&self.fixture.owner.access_token)
            .header("checklist-command-id", mutation.command_id)
            .header("checklist-command-admission", mutation.admission.unwrap())
            .header("checklist-device-id", &signed.headers.device_id)
            .header(
                "checklist-challenge-id",
                signed.headers.challenge_id.to_string(),
            )
            .header(
                "checklist-signature",
                encode_secret(signed.headers.signature.as_bytes()),
            )
            .header("content-type", "application/json")
            .body(args.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        (status, body)
    }

    async fn start_work(&self) -> Value {
        ok(self
            .post(
                PROJECT,
                "work_claim",
                json!({"task_id":WORK,"expected_revision":1,
            "phase":"implementation","policy_revision":1}),
            )
            .await)
    }

    async fn apply_new_policy(&self) {
        let project = ok(self.post(PROJECT, "policy_apply", json!({
            "policy":{"required_gates":["review","human_approval"]},
            "mode":"checkpoint_active","expected_revision":1,"reason":"Reconcile current work"
        })).await);
        assert_eq!(project["policy_revision"], 2);
    }

    async fn checkpoint_for_new_policy(&self, claim: &Value) -> Value {
        self.apply_new_policy().await;
        self.save_checkpoint(claim).await
    }

    async fn save_checkpoint(&self, claim: &Value) -> Value {
        let checkpoint = ok(self
            .post(
                PROJECT,
                "work_checkpoint",
                json!({
                    "attempt_id":claim["id"],"claim_token":claim["claim_token"],"task_id":WORK,
                    "progress":"Read the revised workflow and saved progress"
                }),
            )
            .await);
        assert!(checkpoint["checkpoint_id"].is_string());
        self.ack_observation(claim).await
    }

    async fn ack_observation(&self, claim: &Value) -> Value {
        let (ticket_revision, attempt_revision): (i64, i64) = sqlx::query_as(
            "SELECT t.revision::bigint,a.revision::bigint
             FROM checklist.tickets t JOIN checklist.attempts a ON (a.project_id,a.id)=(t.project_id,t.active_attempt_id)
             WHERE t.project_id=$1 AND t.id=$2 AND a.id=$3",
        ).bind(PROJECT).bind(WORK).bind(claim["id"].as_str().unwrap())
            .fetch_one(&self.fixture.pool).await.unwrap();
        json!({"task_id":WORK,"attempt_id":claim["id"],"claim_token":claim["claim_token"],
            "expected_revision":ticket_revision,"expected_attempt_revision":attempt_revision,
            "policy_revision":2,"reason":CHANGE_REASON})
    }

    async fn prior_review(&self) -> Value {
        let mut db = self.fixture.pool.begin().await.unwrap();
        seed_review_target(&mut db).await;
        let token = "1".repeat(64);
        let verifier = ring::hmac::sign(
            &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token.as_bytes()),
            b"checklist.work.claim.v1",
        );
        sqlx::query(
            "INSERT INTO checklist.attempts(project_id,id,revision,task_id,principal,phase,state,
               token_verifier,token_epoch,review_request_id,manifest_id,gate,authority_incarnation,authority_epoch)
             VALUES($1,'prior-review-attempt',1,$2,$3,'review','active',$4,1,'request','published','review',$5,1)",
        ).bind(PROJECT).bind(REVIEW).bind(OWNER_PRINCIPAL)
            .bind(verifier.as_ref()).bind(self.fixture.store.identity().incarnation)
            .execute(&mut *db).await.unwrap();
        sqlx::query("UPDATE checklist.tickets SET active_attempt_id='prior-review-attempt',current_manifest_id='published'
                     WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(REVIEW).execute(&mut *db).await.unwrap();
        db.commit().await.unwrap();
        json!({"task_id":REVIEW,"attempt_id":"prior-review-attempt","claim_token":token,
            "continuation":"review","reason":"Return the prior review for independent pickup"})
    }
}

fn registry(fixture: &Fixture) -> Registry {
    static OUTPUT: LazyLock<Arc<Semaphore>> =
        LazyLock::new(|| Arc::new(Semaphore::new(8 * 1024 * 1024)));
    let (_, wakes) = watch::channel(());
    Registry::new(
        Config {
            pool: fixture.pool.clone(),
            store: fixture.store.clone(),
            origin: Origin::parse("https://identity.example").unwrap(),
            identity: fixture.service.clone(),
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [7; 32],
            key_version: 1,
            transfer_origin: None,
            objects: None,
        },
        wakes,
        |_, value| Json(value.clone()).into_response(),
        |_, raw| raw.to_owned().into_response(),
        |_, bytes| {
            OUTPUT
                .clone()
                .try_acquire_many_owned(bytes.try_into().ok()?)
                .ok()
        },
    )
}

async fn seed_tickets(db: &mut PgConnection) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'queued',1,'Queued','queued',0),($1,'active',1,'Active','active',1),
              ($1,'review',1,'Review','review',2)",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'epic','ID-E1',1,'Fixture')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness,assigned_owner)
        VALUES($1,$2,'ID-1',1,'epic','queued','Owner work','work','ready',true),
              ($1,$3,'ID-2',1,'epic','review','Prior review','work','ready',false)")
        .bind(PROJECT).bind(WORK).bind(REVIEW).execute(db).await.unwrap();
}

async fn seed_review_target(db: &mut PgConnection) {
    let text = "Retained decision";
    let evidence = json!({"kind":"decision","artifact_refs":[],"acceptance_evidence":[],
        "decision":{"text":text,"sha256":Digest::hash(text.as_bytes())}});
    sqlx::query("INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
                 VALUES($1,'published',1,$2,$3,1,statement_timestamp(),$4)")
        .bind(PROJECT).bind(REVIEW).bind(Digest::canonical(&evidence).unwrap().as_bytes())
        .bind(json!({"evidence":evidence})).execute(&mut *db).await.unwrap();
    sqlx::query("INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
                 VALUES($1,'request',1,$2,'published','review','active',statement_timestamp())")
        .bind(PROJECT).bind(REVIEW).execute(db).await.unwrap();
}
