use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, OWNER_ID, PROJECT, command_digest, native_binding,
};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{Digest, Envelope, Permission};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const SAVE: &str = "project_settings_save";
const SWIFT_EXPECTATIONS: &str = include_str!("../../fixtures/3A0/rule-switch.json");

struct Routes {
    base: String,
    client: Client,
    task: tokio::task::JoinHandle<()>,
}

impl Routes {
    async fn new(fixture: &Fixture) -> Self {
        fn project(_: &Extensions, value: &Value) -> Response {
            Json(value).into_response()
        }
        let router =
            checklist_api_identity::identity::router(fixture.service.clone(), project, |_| false).merge(
                checklist_api::owner_settings_slice::router(fixture.service.clone(), project),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture loopback");
        let base = format!("http://{}", listener.local_addr().expect("fixture address"));
        let task =
            tokio::spawn(async move { axum::serve(listener, router).await.expect("serve routes") });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .expect("loopback client");
        Self { base, client, task }
    }

    fn read(&self, project: &str) -> RequestBuilder {
        self.client
            .get(format!("{}/v1/projects/{project}/settings", self.base))
    }

    async fn mint(&self, bearer: &str) -> Intent {
        let (_, value) = response(
            self.client
                .post(format!("{}/v1/command-admissions", self.base))
                .bearer_auth(bearer),
            200,
        )
        .await;
        Intent {
            id: serde_json::from_value(value["command_id"].clone()).expect("minted ID"),
            proof: value["command_admission"]
                .as_str()
                .expect("admission proof")
                .to_owned(),
        }
    }

    async fn challenge(&self, owner: &str, intent: &Intent, args: &Value) -> Envelope {
        let (_, value) = response(
            self.client
                .post(format!("{}/v1/auth/owner/challenges", self.base))
                .bearer_auth(owner)
                .header("Content-Type", "application/json")
                .body(
                    json!({
                        "method":SAVE,"project_id":PROJECT,"command_id":intent.id,
                        "payload_sha256":command_digest(SAVE, Some(PROJECT), args),
                    })
                    .to_string(),
                ),
            200,
        )
        .await;
        serde_json::from_value(value["data"].clone()).expect("owner envelope")
    }

    fn save(&self, bearer: &str, intent: &Intent, args: &Value) -> RequestBuilder {
        let mut body = args.clone();
        let validator = body
            .as_object_mut()
            .expect("logical arguments")
            .remove("if_match");
        body["project_id"] = json!(PROJECT);
        body["command_id"] = json!(intent.id);
        let request = self
            .client
            .post(format!("{}/v1/commands/{SAVE}", self.base))
            .bearer_auth(bearer)
            .header("Checklist-Command-Admission", &intent.proof)
            .header("Content-Type", "application/json")
            .body(body.to_string());
        match validator {
            Some(tag) => request.header("If-Match", tag.as_str().expect("scoped validator")),
            None => request,
        }
    }
}

impl Drop for Routes {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Intent {
    id: Uuid,
    proof: String,
}

fn sign(request: RequestBuilder, envelope: &Envelope, key: &Key) -> RequestBuilder {
    request
        .header("Checklist-Device-Id", OWNER_ID)
        .header("Checklist-Challenge-Id", envelope.challenge_id.to_string())
        .header("Checklist-Signature", key.wire_signature(envelope))
}

#[checklist_test_pg::pg_test]
async fn extended_settings_take_work_fence_before_grant_and_skip_it_on_replay() {
    let f = fixture().await;
    let routes = Routes::new(&f).await;
    let owner = &f.owner.access_token;
    let args = json!({
        "expected_revision":7,
        "policy":{"agent_rule_changes":"owner_only"},
        "work_health_settings":{"enabled":true,"inactivity_minutes":24,"response_grace_minutes":20},
    });
    let intent = routes.mint(owner).await;
    let envelope = routes.challenge(owner, &intent, &args).await;
    let save = || sign(routes.save(owner, &intent, &args), &envelope, &f.owner_key);
    let mut fence = f.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut fence, PROJECT)
        .await
        .unwrap();
    fence.commit().await.unwrap();

    let mut fence = f.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut fence, PROJECT)
        .await
        .unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *fence)
        .await
        .unwrap();
    let request = tokio::spawn(response(save(), 200));
    tokio::time::timeout(
        Duration::from_millis(400),
        wait_for_work_fence(&f.pool, blocker),
    )
    .await
    .expect("signed save must wait on the project work fence");
    let grant = sqlx::query(
        "SELECT 1 FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2 FOR UPDATE NOWAIT",
    ).bind(PROJECT).bind(OWNER_ID).execute(&mut *fence).await;
    fence.rollback().await.unwrap();
    grant.expect("waiting for the work fence must leave the grant unlocked");
    let (_, committed) = request.await.unwrap();
    assert_eq!(
        committed["data"]["work_health_settings"]["inactivity_minutes"],
        24
    );

    let mut fence = f.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut fence, PROJECT)
        .await
        .unwrap();
    let (_, replay) = response(save(), 200).await;
    assert_eq!(replay, committed);
    fence.rollback().await.unwrap();
}

async fn wait_for_work_fence(pool: &sqlx::PgPool, blocker: i32) {
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_stat_activity
             WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid))
               AND query LIKE 'SELECT project_id::text FROM checklist.project_work_fences%')",
        )
        .bind(blocker)
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn response(request: RequestBuilder, expected: u16) -> (reqwest::header::HeaderMap, Value) {
    let reply = request.send().await.expect("fixture HTTP response");
    let status = reply.status().as_u16();
    let headers = reply.headers().clone();
    let data = if status == 304 {
        Value::Null
    } else {
        serde_json::from_slice(&reply.bytes().await.expect("response body"))
            .expect("structured JSON response")
    };
    assert_eq!(
        status, expected,
        "response code field: {}",
        data["error"]["code"]
    );
    (headers, data)
}

async fn fixture() -> Fixture {
    let trace: Value = serde_json::from_str(SWIFT_EXPECTATIONS).expect("Swift fixture");
    let f = Fixture::new().await;
    f.store
        .prepare_event_window()
        .await
        .expect("event partitions");
    sqlx::query(
        "UPDATE checklist.projects SET revision=7, settings_revision=4, policy_revision=3,
         agent_rule_changes='allowed', details=$2 WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(json!({"policy":trace["policy_history"][0]["policy"]}))
    .execute(&f.pool)
    .await
    .expect("synthetic initial settings");
    f
}

fn expect_settings(reply: &Value, expected: &Value) {
    let mut expected = expected.clone();
    expected["id"] = json!(PROJECT);
    assert_eq!(reply["data"], expected);
}

#[path = "trace.rs"]
mod trace;

#[checklist_test_pg::pg_test]
async fn real_routes_follow_swift_switch_and_revision_sequence() {
    trace::check_rule_switch().await;
}

#[checklist_test_pg::pg_test]
async fn scoped_if_match_is_signed_and_binds_the_terminal_receipt() {
    let f = fixture().await;
    let (key, machine) = f.machine(Permission::Write).await;
    let worker = f.agent(&key, &machine, &native_binding()).await;
    let routes = Routes::new(&f).await;
    let (owner_tag, worker_tag) = check_scoped_tags(&f, &routes, &worker.access_token).await;
    let (intent, envelope, args, swapped, revision_only) =
        check_if_match_proofs(&f, &routes, owner_tag, worker_tag).await;
    check_if_match_replay(
        &f,
        &routes,
        &intent,
        &envelope,
        &args,
        [&swapped, &revision_only],
    )
    .await;
}

async fn check_scoped_tags(f: &Fixture, routes: &Routes, worker: &str) -> (String, String) {
    let (headers, initial) = response(routes.read(PROJECT).bearer_auth(worker), 200).await;
    let worker_tag = headers["etag"].to_str().expect("worker ETag");
    let binding: Value = sqlx::query_scalar(
        "SELECT jsonb_build_array(i.server_id, i.incarnation, i.authority_epoch,
                                  g.issuer_id, b.generation, g.generation)
         FROM checklist.project_grants g JOIN checklist.issuer_bindings b ON b.id=g.issuer_id
         CROSS JOIN checklist.installation i WHERE g.project_id=$1 AND g.issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(OWNER_ID)
    .fetch_one(&f.pool)
    .await
    .expect("owner scope binding");
    let digest = Digest::canonical(&("project_settings_get", binding, &initial["data"]))
        .expect("owner settings validator digest");
    let owner_tag = format!("\"7-{digest}\"");
    assert!(worker_tag.starts_with("\"7-"));
    assert_ne!(owner_tag, worker_tag);

    (owner_tag, worker_tag.to_owned())
}

async fn check_if_match_proofs(
    f: &Fixture,
    routes: &Routes,
    owner_tag: String,
    worker_tag: String,
) -> (Intent, Envelope, Value, Value, Value) {
    let owner = &f.owner.access_token;
    let revision_only = json!({"expected_revision":7,"policy":{"agent_rule_changes":"owner_only"}});
    let mut args = revision_only.clone();
    args["if_match"] = json!(owner_tag);
    let mut swapped = revision_only.clone();
    swapped["if_match"] = json!(worker_tag);

    let intent = routes.mint(owner).await;
    let unsigned_tag = routes.challenge(owner, &intent, &revision_only).await;
    response(
        sign(
            routes.save(owner, &intent, &args),
            &unsigned_tag,
            &f.owner_key,
        ),
        403,
    )
    .await;

    let envelope = routes.challenge(owner, &intent, &args).await;
    response(
        sign(
            routes.save(owner, &intent, &swapped),
            &envelope,
            &f.owner_key,
        ),
        403,
    )
    .await;

    let mismatch = routes.mint(owner).await;
    let mismatch_envelope = routes.challenge(owner, &mismatch, &swapped).await;
    let (_, denied) = response(
        sign(
            routes.save(owner, &mismatch, &swapped),
            &mismatch_envelope,
            &f.owner_key,
        ),
        412,
    )
    .await;
    assert_eq!(denied["error"]["details"], json!({"current_revision":7}));

    (intent, envelope, args, swapped, revision_only)
}

async fn check_if_match_replay(
    f: &Fixture,
    routes: &Routes,
    intent: &Intent,
    envelope: &Envelope,
    args: &Value,
    changed: [&Value; 2],
) {
    let owner = &f.owner.access_token;
    let mut header_only = args.clone();
    header_only
        .as_object_mut()
        .expect("command args")
        .remove("expected_revision");
    let (_, saved) = response(
        sign(
            routes.save(owner, intent, &header_only),
            envelope,
            &f.owner_key,
        ),
        200,
    )
    .await;
    let (_, replay) = response(
        sign(routes.save(owner, intent, args), envelope, &f.owner_key),
        200,
    )
    .await;
    assert_eq!(saved, replay);
    for changed in changed {
        let (_, conflict) = response(
            sign(routes.save(owner, intent, changed), envelope, &f.owner_key),
            409,
        )
        .await;
        assert_eq!(conflict["error"]["code"], "IDEMPOTENCY_CONFLICT");
    }
}

#[checklist_test_pg::pg_test]
async fn worker_read_uses_one_authenticated_snapshot() {
    let f = fixture().await;
    let (key, machine) = f.machine(Permission::Read).await;
    let worker = f.agent(&key, &machine, &native_binding()).await;
    let routes = Routes::new(&f).await;
    let before = f.checkouts();
    response(routes.read(PROJECT).bearer_auth(&worker.access_token), 200).await;
    assert_eq!(f.checkouts() - before, 1);
    response(routes.read(PROJECT).bearer_auth("malformed"), 401).await;
    response(routes.read(PROJECT).bearer_auth(&f.owner.access_token), 403).await;
    response(
        routes.read(OTHER_PROJECT).bearer_auth(&worker.access_token),
        403,
    )
    .await;
}

#[checklist_test_pg::pg_test]
async fn simultaneous_signed_saves_cannot_share_a_project_revision() {
    let f = fixture().await;
    let routes = Routes::new(&f).await;
    let owner = &f.owner.access_token;
    let args = json!({"expected_revision":7,"policy":{"agent_rule_changes":"owner_only"}});
    let first = routes.mint(owner).await;
    let second = routes.mint(owner).await;
    let first_envelope = routes.challenge(owner, &first, &args).await;
    let second_envelope = routes.challenge(owner, &second, &args).await;
    let (first, second) = tokio::join!(
        sign(
            routes.save(owner, &first, &args),
            &first_envelope,
            &f.owner_key
        )
        .send(),
        sign(
            routes.save(owner, &second, &args),
            &second_envelope,
            &f.owner_key
        )
        .send(),
    );
    let mut outcomes = [
        first.expect("first reply").status().as_u16(),
        second.expect("second reply").status().as_u16(),
    ];
    outcomes.sort();
    assert_eq!(outcomes, [200, 412]);
    let stored: (i64, i64, i64, String) = sqlx::query_as(
        "SELECT revision::bigint, settings_revision::bigint, policy_revision::bigint, agent_rule_changes
         FROM checklist.projects WHERE id=$1",
    ).bind(PROJECT).fetch_one(&f.pool).await.expect("committed project settings");
    assert_eq!(stored, (8, 5, 4, "owner_only".into()));
}
