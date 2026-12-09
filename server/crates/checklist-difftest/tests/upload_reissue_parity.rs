//! Explicit continuation of the exact reservation across an HTTP reconnect.
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "upload_reissue_parity/quota.rs"]
mod quota;

use axum::{Json, http::StatusCode, response::IntoResponse, routing::head};
use checklist_api_registry::registry::{
    Access, Config, ObjectServices, Registry, deployment_routes,
};
use checklist_domain::identity::{Audience, Digest, Origin, Permission, encode_secret};
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    versions::Objects,
};
use checklist_store_identity::Credentials;
use checklist_store_runtime::media_intake::MediaObjects;
use identity_fixture::{
    Fixture, Key, OTHER_PROJECT, OWNER_ID, PROJECT, RECOVERY_TEST_KEY, machine_approval,
    native_binding, sign_command,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch};
use uuid::Uuid;

const ROUTE: &str = "/v1/projects/{project_id}/uploads/{upload_id}/reissue";

#[test]
fn upload_reissue_is_a_client_post_in_the_deployment_manifest() {
    let matches = deployment_routes()
        .unwrap()
        .into_iter()
        .filter(|route| route.path == ROUTE)
        .collect::<Vec<_>>();
    assert_eq!(matches.len(), 1);
    assert_eq!(
        (matches[0].method, matches[0].access),
        ("POST", Access::Client)
    );
}

#[tokio::test]
async fn upload_reissue_uses_original_reservation_and_rejects_foreign_scope() {
    let h = Harness::start().await;
    let first = h.reserve_owner().await;
    let original = first.upload();
    let replacement = succeed(
        h.reissue(PROJECT, original, &first.selector, &h.fixture.owner)
            .await,
    );
    assert_eq!(
        replacement["reservation_command_id"],
        first.selector["reservation_command_id"]
    );
    for field in [
        "upload_id",
        "object_id",
        "object_version",
        "size",
        "sha256",
        "expires_at",
    ] {
        assert!(replacement["data"][field] == first.data[field], "{field}");
    }
    assert!(replacement["data"]["transfer"]["url"].is_string());
    assert!(replacement["data"]["transfer"]["url"] != first.data["transfer"]["url"]);
    assert_eq!(h.grants(original).await, 2);
    assert_eq!(h.reservations().await, 1);
    assert!(!h.journal_has_handle(&first).await);

    refused(
        h.reissue(OTHER_PROJECT, original, &first.selector, &h.fixture.owner)
            .await,
        StatusCode::NOT_FOUND,
    );
    let second = h.reserve_owner().await;
    refused(
        h.reissue(PROJECT, second.upload(), &first.selector, &h.fixture.owner)
            .await,
        StatusCode::NOT_FOUND,
    );
    let foreign = h.agent().await;
    refused(
        h.reissue(PROJECT, original, &first.selector, &foreign)
            .await,
        StatusCode::NOT_FOUND,
    );
    assert_eq!(h.grants(original).await, 2);
    assert_eq!(h.grants(second.upload()).await, 1);
}

#[tokio::test]
async fn upload_reissue_refuses_changed_or_used_reservations() {
    let h = Harness::start().await;
    let first = h.reserve_owner().await;
    let upload = first.upload();
    for (field, incorrect) in [
        ("object_version", json!(2)),
        ("sha256", json!(Digest::hash(b"changed bytes"))),
    ] {
        let mut changed = first.selector.clone();
        changed[field] = incorrect;
        refused(
            h.reissue(PROJECT, upload, &changed, &h.fixture.owner).await,
            StatusCode::PRECONDITION_FAILED,
        );
    }
    h.note_admitted_put(upload).await;
    refused(
        h.reissue(PROJECT, upload, &first.selector, &h.fixture.owner)
            .await,
        StatusCode::CONFLICT,
    );
    assert_eq!(h.grants(upload).await, 1);

    let changed = h.reserve_owner().await;
    h.change_original_digest(changed.upload()).await;
    refused(
        h.reissue(
            PROJECT,
            changed.upload(),
            &changed.selector,
            &h.fixture.owner,
        )
        .await,
        StatusCode::CONFLICT,
    );
    assert_eq!(h.grants(changed.upload()).await, 1);

    let unchanged = h.reserve_owner().await;
    h.fence_original_grant().await;
    refused(
        h.reissue(
            PROJECT,
            unchanged.upload(),
            &unchanged.selector,
            &h.fixture.owner,
        )
        .await,
        StatusCode::CONFLICT,
    );
    assert_eq!(h.grants(unchanged.upload()).await, 1);
}

#[tokio::test]
async fn upload_reissue_refuses_changed_or_trashed_ticket_reservations() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let mut input = reserve_args();
    input["task_id"] = json!("upload-ticket");
    let reservation = h.reserve_owner_with(&input).await;
    let reply = h
        .reissue(
            PROJECT,
            reservation.upload(),
            &reservation.selector,
            &h.fixture.owner,
        )
        .await;
    assert!(succeed(reply)["data"]["transfer"]["url"].is_string());
    assert_eq!(h.grants(reservation.upload()).await, 2);

    h.edit_ticket(false).await;
    h.refused_without_new_grant(&reservation, StatusCode::CONFLICT, "UPLOAD_REISSUE_REFUSED")
        .await;
    h.edit_ticket(true).await;
    h.refused_without_new_grant(&reservation, StatusCode::NOT_FOUND, "NOT_FOUND")
        .await;
}

#[tokio::test]
async fn upload_reissue_refuses_exact_expired_reservation() {
    let h = Harness::start().await;
    let reservation = h.reserve_owner().await;
    h.expire_original_deadline(&reservation).await;
    h.refused_without_new_grant(&reservation, StatusCode::CONFLICT, "UPLOAD_REISSUE_REFUSED")
        .await;
}

#[tokio::test]
async fn enrolled_worker_reissues_only_its_own_exact_reservation() {
    let h = Harness::start().await;
    let agent = h.agent().await;
    let admission = h
        .fixture
        .service
        .mint(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    let command = admission.command_id.to_string();
    let request = h
        .request("uploads", PROJECT, &agent)
        .header("checklist-command-id", &command)
        .header("checklist-command-admission", admission.proof());
    let first = Reservation::read(&command, send(request, &reserve_args()).await);
    let exact = succeed(
        h.reissue(PROJECT, first.upload(), &first.selector, &agent)
            .await,
    );
    assert!(exact["data"]["transfer"]["url"] != first.data["transfer"]["url"]);
    assert_eq!(exact["data"]["object_id"], first.data["object_id"]);
    assert_eq!(h.grants(first.upload()).await, 2);
}

#[tokio::test]
async fn interrupted_capture_replaces_only_the_proven_missing_reservation_when_quota_is_full() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let (input, abandoned) = h.fill_capture_quota().await;
    h.note_admitted_put(abandoned.upload()).await;
    h.assert_capture_at_quota(&input).await;
    h.note_ended_put(abandoned.upload()).await;
    assert_eq!(h.reservations().await, 4);
    let replacement = h.reserve_owner_with(&input).await;
    assert_ne!(replacement.upload(), abandoned.upload());
    assert_ne!(replacement.data["object_id"], abandoned.data["object_id"]);
    assert_ne!(
        replacement.data["object_series_id"],
        abandoned.data["object_series_id"]
    );
    assert_eq!(h.reservations().await, 5);
    h.refused_without_new_grant(&abandoned, StatusCode::CONFLICT, "UPLOAD_REISSUE_REFUSED")
        .await;
    let (state, receipt): (String, String) = sqlx::query_as(
        "SELECT u.state,r.details->'staging'->>'key'
         FROM checklist.uploads u JOIN checklist.internal_receipts r ON r.subject_id=u.id::text
         WHERE u.id=$1 AND r.family='upload_cleanup'",
    )
    .bind(abandoned.upload())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(state, "quarantined");
    assert_eq!(
        receipt,
        format!("staging/{}/source.archive", abandoned.upload())
    );
}

#[tokio::test]
async fn interrupted_capture_recovers_staged_bytes_at_quota_before_commit_admission() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let (input, abandoned) = h.fill_capture_quota().await;
    h.note_admitted_put(abandoned.upload()).await;
    h.staging_present.store(true, Ordering::Relaxed);
    h.assert_capture_at_quota(&input).await;
    h.note_ended_put(abandoned.upload()).await;
    quota::age(&h, &[abandoned.upload()]).await;

    let mut changed = input.clone();
    changed["sha256"] = json!(Digest::hash(b"different capture"));
    h.assert_capture_at_quota(&changed).await;
    let (_, reply) = h.owner_reservation(&input).await;
    let fresh = succeed(reply)["data"].clone();
    assert_eq!(fresh["upload_id"], json!(abandoned.upload()));
    assert_eq!(fresh["object_id"], abandoned.data["object_id"]);
    assert_eq!(fresh["staged_recovery"], true);
    assert!(fresh.get("transfer").is_none());
    assert_eq!(h.grants(abandoned.upload()).await, 1);
    assert_eq!(h.reservations().await, 4);

    h.edit_ticket(false).await;
    h.assert_capture_at_quota(&input).await;
}

struct Reservation {
    data: Value,
    selector: Value,
}

impl Reservation {
    fn read(command: &str, reply: (StatusCode, Value)) -> Self {
        let data = succeed(reply)["data"].clone();
        assert!(data["transfer"]["url"].is_string());
        let selector = json!({"reservation_command_id":command,
            "object_version":data["object_version"],"sha256":data["sha256"]});
        Self { data, selector }
    }

    fn upload(&self) -> Uuid {
        self.data["upload_id"].as_str().unwrap().parse().unwrap()
    }
}

fn reserve_args() -> Value {
    let bytes = b"fixture media upload";
    json!({"kind":"media","name":"clip.txt","size":bytes.len(),"sha256":Digest::hash(bytes)})
}

struct Harness {
    fixture: Fixture,
    endpoint: String,
    client: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
    staging_present: Arc<AtomicBool>,
}

impl Harness {
    async fn start() -> Self {
        let fixture = Fixture::new().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let staging_present = Arc::new(AtomicBool::new(false));
        let observed = staging_present.clone();
        let app = assembled_router(&fixture, &endpoint)
            .route("/managed-fixture", head(|| async { StatusCode::OK }))
            .route("/managed-fixture/", head(|| async { StatusCode::OK }))
            .route(
                "/managed-fixture/{*key}",
                head(move || async move {
                    if observed.load(Ordering::Relaxed) {
                        StatusCode::OK
                    } else {
                        StatusCode::NOT_FOUND
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            fixture,
            endpoint,
            client,
            server,
            staging_present,
        }
    }

    fn request(&self, leaf: &str, project: &str, actor: &Credentials) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/v1/projects/{project}/{leaf}", self.endpoint))
            .bearer_auth(&actor.access_token)
            .header("content-type", "application/json")
    }

    async fn fill_capture_quota(&self) -> (Value, Reservation) {
        let mut input = json!({
            "kind":"source_capture","name":"source.archive","task_id":"upload-ticket",
            "size":1_u64 << 30,"sha256":Digest::hash(b"capture")
        });
        let abandoned = self.reserve_owner_with(&input).await;
        for name in ["other1.archive", "other2.archive", "other3.archive"] {
            input["name"] = json!(name);
            self.reserve_owner_with(&input).await;
        }
        input["name"] = json!("source.archive");
        (input, abandoned)
    }

    async fn reserve_owner(&self) -> Reservation {
        self.reserve_owner_with(&reserve_args()).await
    }

    async fn reserve_owner_with(&self, args: &Value) -> Reservation {
        let (command, reply) = self.owner_reservation(args).await;
        Reservation::read(&command, reply)
    }

    async fn assert_capture_at_quota(&self, args: &Value) {
        let (_, reply) = self.owner_reservation(args).await;
        assert_eq!(reply.1["error"]["code"], "UPLOAD_QUOTA_EXCEEDED");
        refused(reply, StatusCode::CONFLICT);
    }

    async fn owner_reservation(&self, args: &Value) -> (String, (StatusCode, Value)) {
        let signed = sign_command(&self.fixture, "upload_reserve", Some(PROJECT), args).await;
        let mutation = signed.mutation();
        let request = self
            .request("uploads", PROJECT, &self.fixture.owner)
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
            );
        (mutation.command_id.to_owned(), send(request, args).await)
    }

    async fn reissue(
        &self,
        project: &str,
        upload: Uuid,
        selector: &Value,
        actor: &Credentials,
    ) -> (StatusCode, Value) {
        send(
            self.request(&format!("uploads/{upload}/reissue"), project, actor),
            selector,
        )
        .await
    }

    async fn refused_without_new_grant(
        &self,
        reservation: &Reservation,
        status: StatusCode,
        code: &str,
    ) {
        let upload = reservation.upload();
        let earlier = self.grants(upload).await;
        let reply = self
            .reissue(PROJECT, upload, &reservation.selector, &self.fixture.owner)
            .await;
        assert_eq!(reply.1["error"]["code"], code);
        refused(reply, status);
        assert_eq!(self.grants(upload).await, earlier);
    }

    async fn seed_ticket(&self) {
        let mut db = self.fixture.pool.begin().await.unwrap();
        for statement in [
            "INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES($1,'upload-epic','UPLOAD-E1',1,'Media uploads')",
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             VALUES($1,'upload-queue',1,'Queued','queued',1)",
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
             VALUES($1,'upload-ticket','UPLOAD-1',1,'upload-epic','upload-queue','Upload clip','work','ready')",
        ] {
            sqlx::query(statement).bind(PROJECT).execute(&mut *db).await.unwrap();
        }
        db.commit().await.unwrap();
    }

    async fn edit_ticket(&self, trashed: bool) {
        let result = sqlx::query(
            "UPDATE checklist.tickets SET title='Retitled clip',revision=revision+1,trashed=$2
             WHERE project_id=$1 AND id='upload-ticket'",
        )
        .bind(PROJECT)
        .bind(trashed)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        assert_eq!(result.rows_affected(), 1);
    }

    async fn expire_original_deadline(&self, reservation: &Reservation) {
        const PAST: &str = "2000-01-01T00:00:00Z";
        let mut db = self.fixture.pool.begin().await.unwrap();
        let expired = sqlx::query(
            "UPDATE checklist.uploads SET expires_at=$2::text::timestamptz WHERE id=$1 AND state='reserved'",
        )
        .bind(reservation.upload()).bind(PAST).execute(&mut *db).await.unwrap();
        assert_eq!(expired.rows_affected(), 1);
        // Model an original deadline in the past, retaining equality between
        // the receipt and reservation so the ordinary expiry check is exercised.
        let receipt = sqlx::query(
            "UPDATE checklist.commands SET result=jsonb_set(result,'{expires_at}',to_jsonb($2::text))
             WHERE command_id=$1 AND method='upload_reserve' AND state='succeeded'",
        )
        .bind(reservation.selector["reservation_command_id"].as_str().unwrap())
        .bind(PAST)
        .execute(&mut *db).await.unwrap();
        assert_eq!(receipt.rows_affected(), 1);
        db.commit().await.unwrap();
    }

    async fn agent(&self) -> Credentials {
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        let mut binding = native_binding();
        binding.capabilities = ["attachment_add".to_owned()].into();
        approval.workspaces[0].capabilities = binding.capabilities.clone();
        let machine = self
            .fixture
            .enroll_approved_machine("upload-fixture-machine", &key, approval)
            .await;
        self.fixture.agent(&key, &machine, &binding).await
    }

    async fn grants(&self, upload: Uuid) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.transfer_grants WHERE upload_id=$1")
            .bind(upload)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    async fn reservations(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.uploads")
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    async fn journal_has_handle(&self, original: &Reservation) -> bool {
        sqlx::query_scalar("SELECT result ? 'transfer' FROM checklist.commands WHERE command_id=$1")
            .bind(
                original.selector["reservation_command_id"]
                    .as_str()
                    .unwrap(),
            )
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    async fn note_admitted_put(&self, upload: Uuid) {
        let rows = sqlx::query("INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline)
            SELECT $1,id,now(),now()+interval '30 seconds' FROM checklist.transfer_grants WHERE upload_id=$2")
            .bind(Uuid::new_v4()).bind(upload).execute(&self.fixture.pool).await.unwrap();
        assert_eq!(rows.rows_affected(), 1);
    }

    async fn note_ended_put(&self, upload: Uuid) {
        let result = sqlx::query(
            "UPDATE checklist.transfer_admissions a
             SET edge_ended_at=now(),proxy_ended_at=now(),finished_at=now()
             FROM checklist.transfer_grants g WHERE g.id=a.grant_id AND g.upload_id=$1",
        )
        .bind(upload)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        assert_eq!(result.rows_affected(), 1);
    }

    async fn change_original_digest(&self, upload: Uuid) {
        sqlx::query(
            "UPDATE checklist.objects o SET sha256=$2 FROM checklist.uploads u
             WHERE u.id=$1 AND u.object_id=o.id",
        )
        .bind(upload)
        .bind(Digest::hash(b"other file").as_bytes())
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    async fn fence_original_grant(&self) {
        sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
            .bind(PROJECT).bind(OWNER_ID).execute(&self.fixture.pool).await.unwrap();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn assembled_router(fixture: &Fixture, endpoint: &str) -> axum::Router {
    let (objects, transfer_origin) = object_services(fixture, endpoint);
    let (_signals, wakes) = watch::channel(());
    let registry = Registry::new(
        Config {
            pool: fixture.pool.clone(),
            store: fixture.store.clone(),
            identity: fixture.service.clone(),
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [81; 32],
            key_version: 1,
            origin: Origin::parse("https://identity.example").unwrap(),
            transfer_origin: Some(transfer_origin.into()),
            objects: Some(objects),
        },
        wakes,
        |_, value| Json(value).into_response(),
        |_, bytes| bytes.to_owned().into_response(),
        |_, _| None,
    );
    registry.routers().ordinary
}

fn object_services(fixture: &Fixture, endpoint: &str) -> (ObjectServices, &'static str) {
    let transfer = "https://upload-edge.example";
    let region = "us-east-1";
    let auth = "fixture";
    let names = BucketNames::new("managed-fixture", "export-fixture").unwrap();
    let maintenance = Arc::new(
        Maintenance::new(
            MaintenanceEndpoint {
                url: endpoint,
                region,
                key: auth,
                secret: auth,
                ca: None,
            },
            names.clone(),
            fixture.pool.clone(),
        )
        .unwrap(),
    );
    let signer = Signer::new(transfer, region, auth, auth, names.clone()).unwrap();
    let bucket =
        checklist_object_operations::s3::connect(endpoint, region, names.managed(), auth, auth)
            .unwrap();
    let media = Arc::new(MediaObjects::new(
        maintenance.clone(),
        bucket,
        names.clone(),
        None,
    ));
    let objects = Arc::new(Objects::new(names, (*maintenance).clone(), Some(signer)));
    (
        ObjectServices {
            objects,
            media,
            maintenance,
        },
        transfer,
    )
}

async fn send(request: reqwest::RequestBuilder, args: &Value) -> (StatusCode, Value) {
    let reply = request.body(args.to_string()).send().await.unwrap();
    assert_eq!(reply.headers()["cache-control"], "no-store");
    let status = reply.status();
    (
        status,
        serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap(),
    )
}

fn succeed((status, body): (StatusCode, Value)) -> Value {
    assert_eq!(status, StatusCode::OK, "{}", body["error"]["code"]);
    body
}

fn refused((status, body): (StatusCode, Value), expected: StatusCode) {
    assert_eq!(status, expected, "{}", body["error"]["code"]);
    assert!(body["data"]["transfer"].is_null());
}
