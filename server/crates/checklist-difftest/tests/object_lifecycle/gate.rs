use crate::admission::Owner;
use checklist_domain::identity::Digest;
use checklist_objects::{
    backend::{BucketNames, Maintenance, SignedTransfer, Signer},
    reads::{Lease, Read, Representation},
    transfer_edge::{Authority as EdgeAuthority, Edge},
    uploads::{CommitOperation, CommitOutcome, Rejection, Reserve, Upload},
    versions::{Error, Issuer, Kind, Objects},
};
use checklist_store::{
    Store,
    admission::{OperationState, ReceiptBody, ReceiptOutcome},
    base::{Identity, InitialMode},
};
use reqwest::{Method, StatusCode, Url};
use rustls::{
    ServerConfig,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use serde_json::Value;
use sqlx::{
    ConnectOptions, PgPool, Postgres, Transaction,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{net::SocketAddr, str::FromStr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

const HOST: &str = "objects.test";
const ORIGIN: &str = "https://objects.test";
const BASELINE: &str = include_str!("../../../checklist-store/migrations/020000_baseline.sql");
const IDENTITY: &str = include_str!("../../../checklist-store/migrations/020100_identity.sql");
const LIFECYCLE: &str =
    include_str!("../../../checklist-store/migrations/040100_object_lifecycle.sql");
const FIXTURE: &str = include_str!("../../fixtures/4A/managed-range.json");

struct Fixture {
    database: String,
    garage: SocketAddr,
    pool: PgPool,
    service: Arc<Objects>,
    server: Uuid,
    incarnation: Uuid,
    project: String,
    ticket: String,
}

impl Fixture {
    async fn new() -> Self {
        let base = std::env::var("CHECKLIST_TEST_DATABASE_URL").expect("disposable PostgreSQL URL");
        let mut database = Url::parse(&base).expect("fixture URL");
        assert_eq!(database.host_str(), Some("127.0.0.1"));
        assert!(database.password().is_none());
        let garage: SocketAddr = std::env::var("CHECKLIST_TEST_S3_ADDR")
            .expect("disposable Garage address")
            .parse()
            .unwrap();
        assert!(garage.ip().is_loopback());

        let make_pool = |url: &str| {
            PgPoolOptions::new().max_connections(8).connect_lazy_with(
                PgConnectOptions::from_str(url)
                    .unwrap()
                    .disable_statement_logging(),
            )
        };
        let root = make_pool(&base);
        let name = format!("fixture_4a_{}", Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&root)
            .await
            .unwrap();
        root.close().await;
        database.set_path(&name);
        let pool = make_pool(database.as_str());
        let postgres: String = sqlx::query_scalar("SHOW server_version_num")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(postgres.starts_with("19"), "fixture requires PostgreSQL 19");
        for migration in [BASELINE, IDENTITY, LIFECYCLE] {
            let mut tx = pool.begin().await.unwrap();
            sqlx::raw_sql(migration).execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        }
        let server = Uuid::new_v4();
        let incarnation = Uuid::new_v4();
        Store::initialize(
            &pool,
            Identity {
                server_id: server,
                incarnation,
            },
            InitialMode::Writable,
        )
        .await
        .expect("initialize fixture installation and removal fence");
        let project = Uuid::new_v4().to_string();
        let ticket = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,policy_revision,
            taxonomy_revision,settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
            VALUES($1,1,'Fixture','FX','owner_only',1,1,1,1,30,2,2,1)")
            .bind(&project).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)")
            .bind(&project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            VALUES($1,'fixture-ready',1,'Ready','queued',1)",
        )
        .bind(&project)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.epics(project_id,id,key,revision,name)
            VALUES($1,'fixture-epic','FX-E1',1,'Fixture')",
        )
        .bind(&project)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,created_at,updated_at)
            VALUES($1,$2,'FX-1',1,'fixture-epic','fixture-ready','Fixture','ready',clock_timestamp(),clock_timestamp())")
            .bind(&project).bind(&ticket).execute(&pool).await.unwrap();

        let names = buckets();
        let maintenance = Maintenance::new(
            &format!("http://{garage}"),
            "us-east-1",
            fixture_constant("KEY"),
            fixture_constant("SECRET"),
            None,
            names.clone(),
            pool.clone(),
        )
        .unwrap();
        let signer = Signer::new(
            ORIGIN,
            "us-east-1",
            fixture_constant("KEY"),
            fixture_constant("SECRET"),
            names,
        )
        .unwrap();
        Self {
            database: database.into(),
            garage,
            pool,
            service: Arc::new(Objects::new(buckets(), maintenance, Some(signer))),
            server,
            incarnation,
            project,
            ticket,
        }
    }

    async fn owner(&self) -> String {
        let owner = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
            VALUES($1,$1,'owner_device',1,clock_timestamp())",
        )
        .bind(&owner)
        .execute(&self.pool)
        .await
        .unwrap();
        self.grant_owner(&owner).await;
        owner
    }

    async fn grant_owner(&self, owner: &str) {
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
            VALUES($1,$2,1,'[]')",
        )
        .bind(&self.project)
        .bind(owner)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn brokered_reader(&self) -> (String, String) {
        let machine = Uuid::new_v4().to_string();
        let workspace = Uuid::new_v4().to_string();
        let reader = Uuid::new_v4().to_string();
        let mut db = self.tx().await;
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
            VALUES ($1,$1,'machine',1,now()),($2,$2,'agent_session',1,now())",
        )
        .bind(&machine)
        .bind(&reader)
        .execute(&mut *db)
        .await
        .unwrap();
        sqlx::query(r#"INSERT INTO checklist.identity_machines VALUES($1,'["codex"]')"#)
            .bind(&machine)
            .execute(&mut *db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,
                 root_fingerprint,binding_scope,permission) VALUES($1,$2,$3,1,'fixture',$4,'fixture','read')")
            .bind(&workspace).bind(&self.project).bind(&machine).bind([42u8;32].as_slice())
            .execute(&mut *db).await.unwrap();
        sqlx::query(r#"INSERT INTO checklist.identity_workspace_capabilities VALUES($1,'["attachment_read"]')"#)
            .bind(&workspace).execute(&mut *db).await.unwrap();
        sqlx::query(r#"INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
            VALUES($1,$2,1,NULL,'["attachment_read"]'),($1,$3,1,$4,'["attachment_read"]')"#)
            .bind(&self.project).bind(&machine).bind(&reader).bind(&workspace)
            .execute(&mut *db).await.unwrap();
        sqlx::query("INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,authorization_generation,state)
            VALUES($1,1,$1,$2,'codex',1,'active')")
            .bind(&reader).bind(&machine).execute(&mut *db).await.unwrap();
        let attestation = serde_json::json!({
            "workspace_id": workspace, "root_ref": "fixture", "root_fingerprint": "2a".repeat(32),
            "binding_scope": "fixture", "provider": "codex", "roles": ["worker"],
            "capabilities": ["attachment_read"]
        });
        sqlx::query("INSERT INTO checklist.identity_broker_sessions VALUES($1,1,$2,1,1,$3)")
            .bind(&reader)
            .bind(&workspace)
            .bind(attestation)
            .execute(&mut *db)
            .await
            .unwrap();
        db.commit().await.unwrap();
        (reader, workspace)
    }

    async fn tx(&self) -> Transaction<'static, Postgres> {
        self.pool.begin().await.unwrap()
    }

    async fn reserve(&self, owner: &str, bytes: &[u8], old: Option<&Upload>) -> Upload {
        let mut db = self.tx().await;
        let upload = self
            .service
            .reserve(
                &mut db,
                &self.project,
                &issuer(owner),
                &Reserve {
                    task_id: Some(self.ticket.clone()),
                    kind: Kind::Attachment,
                    object_series_id: old.map(|upload| upload.object_series_id),
                    expected_object_id: old.map(|upload| upload.object_id),
                    name: "naïve + file.txt".into(),
                    size: bytes.len() as u64,
                    sha256: Digest::hash(bytes).to_string(),
                },
            )
            .await
            .unwrap();
        db.commit().await.unwrap();
        upload
    }

    async fn put_handle(&self, owner: &str, upload: &Upload) -> Option<SignedTransfer> {
        let mut db = self.tx().await;
        let handle = self
            .service
            .upload_handle(&mut db, &self.project, &issuer(owner), upload.upload_id)
            .await
            .unwrap();
        db.commit().await.unwrap();
        handle.map(|(handle, _)| handle)
    }

    async fn wait_finished(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.transfer_admissions WHERE finished_at IS NULL
                 AND deadline>clock_timestamp())",
            )
            .fetch_one(&self.pool)
            .await
            .unwrap();
            if !active {
                break;
            }
            assert!(Instant::now() < deadline, "both transfer hops did not end");
            sleep(Duration::from_millis(10)).await;
        }
    }

    async fn lease(&self, owner: &str, upload: &Upload, offset: u64, length: u64) -> Lease {
        let mut db = self.tx().await;
        let lease = self
            .service
            .lease(
                &mut db,
                &self.project,
                &issuer(owner),
                &Read {
                    attachment_id: upload.object_series_id.to_string(),
                    representation: Representation::Original,
                    object_version: None,
                    offset: Some(offset),
                    length: Some(length),
                },
            )
            .await
            .unwrap();
        db.commit().await.unwrap();
        lease
    }

    async fn get_handle(&self, owner: &str, lease: &Lease) -> Option<SignedTransfer> {
        let mut db = self.tx().await;
        let grant = self
            .service
            .read_handle(&mut db, &self.project, &issuer(owner), lease)
            .await
            .unwrap();
        db.commit().await.unwrap();
        grant.map(|(handle, _)| handle)
    }

    async fn release(&self, owner: &str, lease: &Lease) -> &'static str {
        let mut db = self.tx().await;
        let state = self
            .service
            .release_reader(&mut db, &self.project, &issuer(owner), &lease.read_hold_id)
            .await
            .unwrap();
        db.commit().await.unwrap();
        state
    }

    async fn gateway(&self, upstream: SocketAddr, deadline: Duration) -> Gateway {
        let cert = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
        let der = cert.cert.der().clone();
        let tls =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![der.clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                        cert.signing_key.serialize_der(),
                    )),
                )
                .unwrap();
        let mut authority =
            EdgeAuthority::connect(&self.database, self.server, self.incarnation, None)
                .await
                .unwrap();
        authority.shorten_deadline(deadline).unwrap();
        let edge = Arc::new(Edge::new(authority, upstream, ORIGIN, buckets(), tls).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let runner = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                edge.accept(socket);
            }
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(reqwest::Certificate::from_der(&der).unwrap())
            .resolve(HOST, address)
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Gateway {
            client,
            port: address.port(),
            runner,
        }
    }
}

fn issuer(id: &str) -> Issuer<'_> {
    Issuer {
        id,
        owner: true,
        capability: "attachment_add",
        write: true,
    }
}

fn buckets() -> BucketNames {
    BucketNames::new(fixture_constant("MANAGED"), fixture_constant("EXPORTS")).unwrap()
}

// Use the already-provisioned public test credentials from the 2C fixture.
fn fixture_constant(name: &str) -> &'static str {
    include_str!("../../../checklist-transfer-edge/src/transfer_edge/qualification/mod.rs")
        .lines()
        .find_map(|line| {
            line.strip_prefix("const ")?
                .strip_prefix(name)?
                .strip_prefix(": &str = \"")?
                .strip_suffix("\";")
        })
        .expect("known public fixture constant")
}

struct Gateway {
    client: reqwest::Client,
    port: u16,
    runner: JoinHandle<()>,
}
impl Drop for Gateway {
    fn drop(&mut self) {
        self.runner.abort();
    }
}
impl Gateway {
    async fn send(&self, method: Method, grant: &SignedTransfer, body: &[u8]) -> reqwest::Response {
        let mut url = grant.url.clone();
        url.set_port(Some(self.port)).unwrap();
        let request = self
            .client
            .request(method.clone(), url)
            .header("host", HOST)
            .headers(grant.headers.clone());
        let request = if method == Method::PUT {
            request.body(body.to_owned())
        } else {
            request
        };
        request
            .send()
            .await
            .unwrap_or_else(|_| panic!("exact transfer request failed"))
    }
}

#[tokio::test]
async fn lifecycle() {
    timeout(Duration::from_secs(90), run())
        .await
        .expect("bounded object lifecycle gate");
}

async fn run() {
    let started = Instant::now();
    let fixture = Fixture::new().await;
    let identity_owner = Owner::new(&fixture.pool, fixture.server, fixture.incarnation).await;
    let owner = identity_owner.id().to_owned();
    fixture.grant_owner(&owner).await;
    let gateway = fixture
        .gateway(fixture.garage, Duration::from_secs(60))
        .await;
    let shared: Value = serde_json::from_str(FIXTURE).unwrap();
    let bytes = shared["body"].as_str().unwrap().as_bytes();
    let first = fixture.reserve(&owner, bytes, None).await;
    let initial = fixture.put_handle(&owner, &first).await.unwrap();
    let replay = fixture.put_handle(&owner, &first).await.unwrap();
    assert!(initial.binding.locator == replay.binding.locator);
    assert!(
        initial
            .binding
            .locator
            .key()
            .starts_with(&format!("staging/{}/", first.upload_id))
    );
    assert!(initial.url.path().ends_with("/na%C3%AFve%20%2B%20file.txt"));
    assert_eq!(
        gateway.send(Method::PUT, &initial, bytes).await.status(),
        StatusCode::OK
    );
    fixture.wait_finished().await;
    assert_eq!(
        gateway.send(Method::PUT, &replay, bytes).await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(fixture.put_handle(&owner, &first).await.is_none());

    let commit = identity_owner
        .sign_commit(&fixture.project, first.upload_id)
        .await;
    let operation = commit.admit(&fixture.service).await;
    let proof = commit.proof_digest();
    commit.assert_state(operation, OperationState::Queued).await;
    assert_command(&fixture, &owner, operation, "queued", None).await;
    let mut db = fixture.tx().await;
    assert!(matches!(
        fixture
            .service
            .start_commit_operation(
                &mut db,
                &fixture.project,
                &issuer(&owner),
                operation,
                "wrong digest"
            )
            .await,
        Err(Error::AdmissionRequired)
    ));
    db.rollback().await.unwrap();
    assert_command(&fixture, &owner, operation, "queued", None).await;
    {
        let left = start_operation(&fixture, &owner, operation, &proof)
            .await
            .unwrap();
        commit
            .assert_state(operation, OperationState::Running)
            .await;
        assert_command(&fixture, &owner, operation, "running", None).await;
        let right = start_operation(&fixture, &owner, operation, &proof)
            .await
            .unwrap();
        let (one, two) = tokio::join!(fixture.service.copy(&left), fixture.service.copy(&right));
        let (one, two) = (one.unwrap(), two.unwrap());
        assert!(one.verified() || two.verified());
        // Lose the in-memory proof after Garage verifies the destination.
    }
    commit
        .assert_state(operation, OperationState::Running)
        .await;
    let replay = commit.submit(&fixture.service).await;
    assert!(
        matches!(
            replay.outcome,
            ReceiptOutcome::Operation(ref current)
                if current.id == operation.id && current.state == OperationState::Running
        ),
        "the same admission must still be running after verified bytes: {replay:?}"
    );
    assert_command(&fixture, &owner, operation, "running", None).await;
    let recovery = start_operation(&fixture, &owner, operation, &proof)
        .await
        .unwrap();
    let recovered = fixture.service.copy(&recovery).await.unwrap();
    assert!(recovered.verified());
    let mut db = fixture.tx().await;
    fixture
        .service
        .finish_commit_operation(
            &mut db,
            &fixture.project,
            &issuer(&owner),
            operation,
            recovered,
        )
        .await
        .unwrap();
    // Roll back a lost publication transaction. No partial link or receipt survives.
    db.rollback().await.unwrap();
    assert_command(&fixture, &owner, operation, "running", None).await;
    let plan = start_operation(&fixture, &owner, operation, &proof)
        .await
        .unwrap();
    let recovered = fixture.service.copy(&plan).await.unwrap();
    assert!(recovered.verified());
    finish_operation(&fixture, &owner, operation, recovered).await;
    assert_command(&fixture, &owner, operation, "succeeded", None).await;
    let completed = commit.receipt().await;
    let ReceiptOutcome::Operation(current) = &completed.outcome else {
        panic!("expected the original publication operation: {completed:?}");
    };
    assert_eq!(current.id, operation.id);
    let OperationState::Succeeded(ReceiptBody::Inline(body)) = &current.state else {
        panic!("expected a published upload receipt: {:?}", current.state);
    };
    assert_eq!(body["upload_id"], first.upload_id.to_string());
    assert_eq!(body["object_id"], first.object_id.to_string());
    assert_eq!(body["state"], "published");
    assert_eq!(commit.submit(&fixture.service).await, completed);
    assert!(
        start_operation(&fixture, &owner, operation, &proof)
            .await
            .is_none()
    );
    let final_key: String =
        sqlx::query_scalar("SELECT object_key FROM checklist.objects WHERE id=$1")
            .bind(first.object_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(
        final_key,
        format!(
            "projects/{}/tickets/{}/attachment/{}/v1/naïve + file.txt",
            fixture.project, fixture.ticket, first.object_series_id
        )
    );
    let after = prepare(&fixture, &owner, &first, operation.command).await;
    assert_eq!(
        published(
            finish(
                &fixture,
                &owner,
                fixture.service.copy(&after).await.unwrap()
            )
            .await
            .unwrap()
        )
        .object_id,
        first.object_id
    );
    println!(
        "4A command pending after staged copy and verified bytes, exact publication after lost result and rollback"
    );

    compare_range(&fixture, &gateway, &owner, &first, &shared).await;
    agent_range(&fixture, &gateway, &first, bytes).await;
    let short = fixture.lease(&owner, &first, 0, 1).await;
    let expired = fixture.get_handle(&owner, &short).await.unwrap();
    sqlx::query(
        "UPDATE checklist.transfer_grants SET created_at=clock_timestamp()-interval '2 seconds',
        expires_at=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(grant_id(&expired))
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        gateway.send(Method::GET, &expired, &[]).await.status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE checklist.storage_holds SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(&short.read_hold_id).execute(&fixture.pool).await.unwrap();
    assert!(fixture.get_handle(&owner, &short).await.is_none());
    println!("4A canonical clipped range, whole SHA-256, cleaned refusal, grant and hold expiry");

    let large = vec![5; 64 * 1024];
    let second = fixture.reserve(&owner, &large, Some(&first)).await;
    let third = fixture.reserve(&owner, &large, Some(&first)).await;
    assert_eq!((second.object_version, third.object_version), (2, 3));
    let snapshot = fixture.lease(&owner, &first, 0, 4).await;
    let before = fixture.get_handle(&owner, &snapshot).await.unwrap();
    for upload in [&second, &third] {
        let signed = fixture.put_handle(&owner, upload).await.unwrap();
        assert_eq!(
            gateway.send(Method::PUT, &signed, &large).await.status(),
            StatusCode::OK
        );
        fixture.wait_finished().await;
    }
    let second_id = claim(&fixture, &owner, &second).await;
    let third_id = claim(&fixture, &owner, &third).await;
    let second_commit = prepare(&fixture, &owner, &second, second_id).await;
    let third_commit = prepare(&fixture, &owner, &third, third_id).await;
    let second_copy = fixture.service.copy(&second_commit).await.unwrap();
    let third_copy = fixture.service.copy(&third_commit).await.unwrap();
    assert!(second_copy.verified() && third_copy.verified());
    let (one, two) = tokio::join!(
        finish(&fixture, &owner, second_copy),
        finish(&fixture, &owner, third_copy),
    );
    let (winner, loser, loser_id) = match (one.unwrap(), two.unwrap()) {
        (CommitOutcome::Published(winner), CommitOutcome::Rejected(Rejection::TargetChanged)) => {
            (winner, &third, third_id)
        }
        (CommitOutcome::Rejected(Rejection::TargetChanged), CommitOutcome::Published(winner)) => {
            (winner, &second, second_id)
        }
        _ => panic!("series lock did not select one exact head"),
    };
    assert_cleanup(&fixture, loser, loser_id, "REVISION_CONFLICT").await;
    let replay = prepare(&fixture, &owner, loser, loser_id).await;
    assert!(matches!(
        finish(
            &fixture,
            &owner,
            fixture.service.copy(&replay).await.unwrap()
        )
        .await
        .unwrap(),
        CommitOutcome::Rejected(Rejection::TargetChanged)
    ));
    assert_eq!(cleanup_receipt(&fixture, winner.upload_id).await, None);
    assert_eq!(cleanup_receipt(&fixture, first.upload_id).await, None);
    assert!(fixture.get_handle(&owner, &snapshot).await.is_none());
    assert_eq!(
        gateway
            .send(Method::GET, &before, &[])
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        &bytes[..4]
    );
    fixture.wait_finished().await;

    exercise_hold(&fixture, &owner, &winner).await;
    for revoke in ["project", "issuer", "deadline"] {
        interrupted_read(&fixture, &winner, revoke).await;
    }
    println!(
        "4A competing versions, exact held old version, both-hop end proof, project/issuer revocation and hard deadline"
    );

    let bad = fixture.reserve(&owner, bytes, None).await;
    let signed = fixture.put_handle(&owner, &bad).await.unwrap();
    let wrong = vec![0; bytes.len()];
    assert!(
        !gateway
            .send(Method::PUT, &signed, &wrong)
            .await
            .status()
            .is_success()
    );
    fixture.wait_finished().await;
    let bad_commit = identity_owner
        .sign_commit(&fixture.project, bad.upload_id)
        .await;
    let bad_operation = bad_commit.admit(&fixture.service).await;
    let bad_proof = bad_commit.proof_digest();
    let bad_commit = start_operation(&fixture, &owner, bad_operation, &bad_proof)
        .await
        .unwrap();
    let observed = fixture.service.copy(&bad_commit).await.unwrap();
    assert_command(&fixture, &owner, bad_operation, "running", None).await;
    finish_operation(&fixture, &owner, bad_operation, observed).await;
    assert_command(
        &fixture,
        &owner,
        bad_operation,
        "failed",
        Some("SOURCE_CHANGED"),
    )
    .await;
    assert!(
        start_operation(&fixture, &owner, bad_operation, &bad_proof)
            .await
            .is_none()
    );
    assert_cleanup(&fixture, &bad, bad_operation.command, "SOURCE_CHANGED").await;
    let expiry = fixture.reserve(&owner, bytes, Some(&winner)).await;
    let signed = fixture.put_handle(&owner, &expiry).await.unwrap();
    assert_eq!(
        gateway.send(Method::PUT, &signed, bytes).await.status(),
        StatusCode::OK
    );
    fixture.wait_finished().await;
    let expiry_id = claim(&fixture, &owner, &expiry).await;
    let before_crash = prepare(&fixture, &owner, &expiry, expiry_id).await;
    assert!(
        fixture
            .service
            .copy(&before_crash)
            .await
            .unwrap()
            .verified()
    );
    sqlx::query("UPDATE checklist.uploads SET expires_at=clock_timestamp() WHERE id=$1")
        .bind(expiry.upload_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let recovered = prepare(&fixture, &owner, &expiry, expiry_id).await;
    let recovered = fixture.service.copy(&recovered).await.unwrap();
    assert!(recovered.verified());
    assert!(matches!(
        finish(&fixture, &owner, recovered).await.unwrap(),
        CommitOutcome::Rejected(Rejection::Expired)
    ));
    assert_cleanup(&fixture, &expiry, expiry_id, "OBJECT_UNAVAILABLE").await;
    attachment_conditionals(&fixture, &identity_owner, &first).await;
    println!(
        "4A wrong bytes and verified copy after expiry stay quarantined; lifecycle {:.2}s",
        started.elapsed().as_secs_f64()
    );
}

async fn attachment_conditionals(fixture: &Fixture, owner: &Owner, upload: &Upload) {
    use crate::object_routes::{ATTACHMENT_METADATA_PATH, router};
    use axum::{Json, response::IntoResponse as _};

    let app = router(
        owner.identity(),
        fixture.pool.clone(),
        fixture.service.clone(),
        |_, body| Json(body.clone()).into_response(),
    );
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let id = upload.object_series_id.to_string();
    let mut url = Url::parse(&format!("http://{address}{ATTACHMENT_METADATA_PATH}")).unwrap();
    url.query_pairs_mut()
        .append_pair("project_id", &fixture.project)
        .append_pair("attachment_id", &id);
    let send = async |validator: Option<&str>| {
        let mut request = client.get(url.clone()).bearer_auth(owner.access());
        if let Some(validator) = validator {
            request = request.header("if-none-match", validator);
        }
        request.send().await.unwrap()
    };
    let response = send(None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response.headers()["etag"].to_str().unwrap();
    assert_eq!(send(Some(etag)).await.status(), StatusCode::NOT_MODIFIED);
    sqlx::query(
        "UPDATE checklist.attachments SET revision=revision+1
         WHERE project_id=$1 AND id=$2",
    )
    .bind(&fixture.project)
    .bind(&id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let changed = send(Some("*")).await;
    assert_eq!(changed.status(), StatusCode::OK);
    assert_ne!(changed.headers()["etag"], etag);
    assert_eq!(send(Some(etag)).await.status(), StatusCode::OK);
    let current = changed.headers()["etag"].to_str().unwrap();
    assert_eq!(send(Some(current)).await.status(), StatusCode::NOT_MODIFIED);
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(&fixture.project)
    .bind(owner.id())
    .execute(&fixture.pool)
    .await
    .unwrap();
    let new_scope = send(Some(current)).await;
    assert_eq!(new_scope.status(), StatusCode::OK);
    let new_tag = new_scope.headers()["etag"].to_str().unwrap();
    assert_ne!(new_tag, current);
    assert_eq!(
        new_tag.split_once('-').unwrap().0,
        current.split_once('-').unwrap().0
    );
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

async fn start_operation(
    fixture: &Fixture,
    owner: &str,
    operation: CommitOperation,
    proof_digest: &str,
) -> Option<checklist_objects::uploads::Commit> {
    let mut db = fixture.tx().await;
    let plan = fixture
        .service
        .start_commit_operation(
            &mut db,
            &fixture.project,
            &issuer(owner),
            operation,
            proof_digest,
        )
        .await
        .unwrap();
    db.commit().await.unwrap();
    plan
}

async fn finish_operation(
    fixture: &Fixture,
    owner: &str,
    operation: CommitOperation,
    result: checklist_objects::uploads::CopyResult<'_>,
) {
    let mut db = fixture.tx().await;
    fixture
        .service
        .finish_commit_operation(&mut db, &fixture.project, &issuer(owner), operation, result)
        .await
        .unwrap();
    db.commit().await.unwrap();
}

async fn assert_command(
    fixture: &Fixture,
    owner: &str,
    operation: CommitOperation,
    state: &str,
    failure: Option<&str>,
) {
    let (operation_state, command_state, semantic, result, error, upload_state, exposed):
        (String, String, bool, Option<Value>, Option<String>, String, bool) = sqlx::query_as(
        "SELECT op.state,c.state,c.semantic_committed,c.result::jsonb,e.outcome_code,u.state,
                EXISTS(SELECT FROM checklist.object_references r WHERE r.object_id=u.object_id AND r.active)
         FROM checklist.operations op JOIN checklist.commands c USING(principal,command_id)
         JOIN checklist.uploads u ON u.id=$3
         LEFT JOIN checklist.commands e ON e.principal=op.principal AND e.command_id=op.error_command_id
            AND e.receipt_kind='operation_error' AND e.state='failed' AND e.replay_until>clock_timestamp()
         WHERE op.id=$1 AND op.principal=$2",
    ).bind(operation.id).bind(owner).bind(operation.upload).fetch_one(&fixture.pool).await.unwrap();
    assert_eq!(
        operation_state, state,
        "command status must reflect publication"
    );
    assert_eq!(error.as_deref(), failure);
    let succeeded = state == "succeeded";
    assert_eq!(semantic, succeeded);
    assert_eq!(exposed, succeeded);
    if succeeded {
        assert_eq!(command_state, "succeeded");
        assert_eq!(upload_state, "published");
        assert_eq!(result.unwrap()["state"], "published");
    } else {
        assert_eq!(command_state, "accepted");
        assert!(result.is_none());
    }
}

async fn claim(fixture: &Fixture, owner: &str, upload: &Upload) -> Uuid {
    let mut db = fixture.tx().await;
    let command = Uuid::new_v4();
    let receipt = fixture
        .service
        .claim_commit(
            &mut db,
            &fixture.project,
            &issuer(owner),
            upload.upload_id,
            command,
        )
        .await
        .unwrap();
    assert_eq!(receipt.state, "copying");
    db.commit().await.unwrap();
    command
}

async fn prepare(
    fixture: &Fixture,
    owner: &str,
    upload: &Upload,
    command: Uuid,
) -> checklist_objects::uploads::Commit {
    let mut db = fixture.tx().await;
    let intent = fixture
        .service
        .prepare_commit(
            &mut db,
            &fixture.project,
            &issuer(owner),
            upload.upload_id,
            command,
        )
        .await
        .unwrap();
    db.commit().await.unwrap();
    intent
}

async fn finish(
    fixture: &Fixture,
    owner: &str,
    result: checklist_objects::uploads::CopyResult<'_>,
) -> Result<CommitOutcome, Error> {
    let mut db = fixture.tx().await;
    let receipt = fixture
        .service
        .finish_commit(&mut db, &fixture.project, &issuer(owner), result)
        .await?;
    db.commit().await.unwrap();
    Ok(receipt)
}

fn published(outcome: CommitOutcome) -> Upload {
    let CommitOutcome::Published(upload) = outcome else {
        panic!("expected a published upload");
    };
    upload
}

async fn cleanup_receipt(fixture: &Fixture, upload: Uuid) -> Option<Value> {
    sqlx::query_scalar(
        "SELECT details::jsonb FROM checklist.internal_receipts
         WHERE family='upload_cleanup' AND subject_id=$1 AND state='quarantined'",
    )
    .bind(upload.to_string())
    .fetch_optional(&fixture.pool)
    .await
    .unwrap()
}

async fn assert_cleanup(fixture: &Fixture, upload: &Upload, command: Uuid, reason: &str) {
    let (upload_state, object_state, bucket, staging_key, object_key, references):
        (String, String, String, String, String, bool) = sqlx::query_as(
        "SELECT u.state, o.state, o.bucket, u.staging_key, o.object_key,
                EXISTS(SELECT FROM checklist.object_references r WHERE r.object_id=o.id AND r.active)
         FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id WHERE u.id=$1",
    )
    .bind(upload.upload_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(upload_state, "quarantined");
    assert_eq!(object_state, "quarantined");
    assert!(!references);
    assert_eq!(
        cleanup_receipt(fixture, upload.upload_id).await.unwrap(),
        serde_json::json!({
            "object_id": upload.object_id, "command_id": command,
            "staging": {"bucket": bucket, "key": staging_key},
            "destination": {"bucket": bucket, "key": object_key},
            "size": upload.size, "sha256": upload.sha256, "reason": reason,
        })
    );
}

fn grant_id(grant: &SignedTransfer) -> Uuid {
    grant.headers["x-checklist-grant"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn compare_range(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    upload: &Upload,
    shared: &Value,
) {
    let offset = shared["offset"].as_u64().unwrap();
    let length = shared["length"].as_u64().unwrap();
    let lease = fixture.lease(owner, upload, offset, length).await;
    let grant = fixture.get_handle(owner, &lease).await.unwrap();
    let response = gateway.send(Method::GET, &grant, &[]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 12-15/16");
    let bytes = response.bytes().await.unwrap();
    assert_eq!(lease.next_offset, lease.size);
    assert_eq!(lease.sha256, upload.sha256);
    assert_eq!(
        serde_json::json!({
            "content": std::str::from_utf8(&bytes).unwrap(), "size": lease.size, "offset": lease.offset,
            "length": lease.length, "eof": lease.eof, "sha256": lease.sha256,
            "chunk_sha256": Digest::hash(&bytes).to_string()
        }),
        shared["expected"]
    );
    fixture.wait_finished().await;
    assert_eq!(fixture.release(owner, &lease).await, "released");
    assert!(fixture.get_handle(owner, &lease).await.is_none());
    assert_eq!(
        gateway.send(Method::GET, &grant, &[]).await.status(),
        StatusCode::FORBIDDEN
    );

    for availability in ["original_cleaned", "available"] {
        sqlx::query(
            "UPDATE checklist.attachments SET availability=$1 WHERE project_id=$2 AND id=$3",
        )
        .bind(availability)
        .bind(&fixture.project)
        .bind(upload.object_series_id.to_string())
        .execute(&fixture.pool)
        .await
        .unwrap();
        if availability == "original_cleaned" {
            let mut db = fixture.tx().await;
            let error = fixture
                .service
                .lease(
                    &mut db,
                    &fixture.project,
                    &issuer(owner),
                    &Read {
                        attachment_id: upload.object_series_id.to_string(),
                        representation: Representation::Original,
                        object_version: None,
                        offset: Some(offset),
                        length: Some(length),
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(error.code(), shared["cleaned_code"].as_str().unwrap());
            db.rollback().await.unwrap();
        }
    }
}

async fn agent_range(fixture: &Fixture, gateway: &Gateway, upload: &Upload, bytes: &[u8]) {
    let (reader, workspace) = fixture.brokered_reader().await;
    let worker = Issuer {
        id: &reader,
        owner: false,
        capability: "attachment_read",
        write: false,
    };
    let mut db = fixture.tx().await;
    let lease = fixture
        .service
        .lease(
            &mut db,
            &fixture.project,
            &worker,
            &Read {
                attachment_id: upload.object_series_id.to_string(),
                representation: Representation::Original,
                object_version: None,
                offset: None,
                length: None,
            },
        )
        .await
        .unwrap();
    let (signed, _) = fixture
        .service
        .read_handle(&mut db, &fixture.project, &worker, &lease)
        .await
        .unwrap()
        .unwrap();
    db.commit().await.unwrap();
    assert_eq!(signed.headers["range"], "bytes=0-15");
    let response = gateway.send(Method::GET, &signed, &[]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.bytes().await.unwrap().as_ref(), bytes);
    fixture.wait_finished().await;
    sqlx::query("UPDATE checklist.identity_workspace_capabilities SET capabilities='[]' WHERE workspace_id=$1")
        .bind(workspace).execute(&fixture.pool).await.unwrap();
    assert_eq!(
        gateway.send(Method::GET, &signed, &[]).await.status(),
        StatusCode::FORBIDDEN
    );
    let mut db = fixture.tx().await;
    assert!(matches!(
        fixture
            .service
            .read_handle(&mut db, &fixture.project, &worker, &lease)
            .await,
        Err(Error::Forbidden)
    ));
    db.rollback().await.unwrap();
    println!(
        "4A broker-bound agent full-file request uses one range; revoked workspace capability blocks mint and edge"
    );
}

async fn exercise_hold(fixture: &Fixture, owner: &str, upload: &Upload) {
    let lease = fixture.lease(owner, upload, 0, upload.size).await;
    let signed = fixture.get_handle(owner, &lease).await.unwrap();
    let (upstream, resume, task) = stall_garage(fixture.garage).await;
    let gateway = fixture.gateway(upstream, Duration::from_secs(20)).await;
    let mut response = gateway.send(Method::GET, &signed, &[]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let first = response.chunk().await.unwrap().unwrap();
    assert!(!first.is_empty());
    assert_eq!(fixture.release(owner, &lease).await, "active");
    assert!(fixture.get_handle(owner, &lease).await.is_none());
    assert_eq!(
        gateway.send(Method::GET, &signed, &[]).await.status(),
        StatusCode::FORBIDDEN
    );
    resume.send(()).unwrap();
    let remaining = response.bytes().await.unwrap();
    assert_eq!(first.len() + remaining.len(), upload.size as usize);
    task.await.unwrap();
    fixture.wait_finished().await;
    assert_eq!(fixture.release(owner, &lease).await, "released");
}

async fn interrupted_read(fixture: &Fixture, upload: &Upload, reason: &str) {
    let owner = fixture.owner().await;
    let lease = fixture.lease(&owner, upload, 0, upload.size).await;
    let signed = fixture.get_handle(&owner, &lease).await.unwrap();
    let lifetime = if reason == "deadline" {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(10)
    };
    let (upstream, resume, task) = stall_garage(fixture.garage).await;
    let gateway = fixture.gateway(upstream, lifetime).await;
    let mut response = gateway.send(Method::GET, &signed, &[]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert!(!response.chunk().await.unwrap().unwrap().is_empty());
    match reason {
        "project" => {
            sqlx::query("UPDATE checklist.project_grants SET generation=generation+1,revoked_at=clock_timestamp()
                WHERE project_id=$1 AND issuer_id=$2")
                .bind(&fixture.project).bind(&owner).execute(&fixture.pool).await.unwrap();
        }
        "issuer" => {
            sqlx::query("UPDATE checklist.issuer_bindings SET generation=generation+1,revoked_at=clock_timestamp()
                WHERE id=$1").bind(&owner).execute(&fixture.pool).await.unwrap();
        }
        "deadline" => sleep(lifetime + Duration::from_millis(150)).await,
        _ => unreachable!(),
    }
    resume.send(()).unwrap();
    assert!(
        response.chunk().await.is_err(),
        "transfer continued after {reason}"
    );
    task.await.unwrap();
    fixture.wait_finished().await;
    let state: String = sqlx::query_scalar("SELECT state FROM checklist.storage_holds WHERE id=$1")
        .bind(&lease.read_hold_id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(state, "active");
}

async fn stall_garage(garage: SocketAddr) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (resume, wait) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut downstream, _) = listener.accept().await.unwrap();
        let mut upstream = TcpStream::connect(garage).await.unwrap();
        upstream
            .write_all(&read_head(&mut downstream).await)
            .await
            .unwrap();
        downstream
            .write_all(&read_head(&mut upstream).await)
            .await
            .unwrap();
        let mut first = [0; 1024];
        upstream.read_exact(&mut first).await.unwrap();
        downstream.write_all(&first).await.unwrap();
        if wait.await.is_ok() {
            let _ = tokio::io::copy(&mut upstream, &mut downstream).await;
        }
    });
    (address, resume, task)
}

async fn read_head(stream: &mut TcpStream) -> Vec<u8> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        assert!(head.len() < 8192);
        head.push(stream.read_u8().await.unwrap());
    }
    head
}
