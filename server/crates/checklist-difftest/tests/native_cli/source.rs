use super::{paired_material, run_supervisor};
use crate::{
    attestation::approve_machine,
    identity_fixture::{Fixture, PROJECT, RECOVERY_TEST_KEY, native_binding},
    work::{call, seed_project, seed_ticket},
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_domain::identity::{Digest, encode_secret};
use checklist_object_operations::backend::BucketNames;
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use serde_json::{Value, json};
use sqlx::ConnectOptions;
use std::{
    fs,
    io::Write,
    net::{SocketAddr, TcpListener},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    task::JoinHandle,
    time::{sleep, timeout},
};
use uuid::Uuid;

use checklist_difftest_support::assembly::transfer_profile;

const INSTRUCTIONS: &[u8] = b"Synthetic native capture instructions.\n";
const MANAGED_BUCKET: &str = "checklist-managed";
const EXPORT_BUCKET: &str = "checklist-exports";

#[checklist_test_pg::pg_test]
#[ignore = "requires a disposable root Linux gate with private cgroups, PostgreSQL and Garage"]
async fn pinned_codex_broker_submits_its_source_capture_for_review() {
    let scratch = PathBuf::from(std::env::var_os("CHECKLIST_6A_SCRATCH").unwrap());
    assert_eq!(scratch, Path::new("/gate-run"));
    let root = scratch.join(format!("6a-capture-{}", Uuid::new_v4()));
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let fixture = Fixture::new().await;
    seed_project(&fixture).await;
    let task = seed_ticket(&fixture).await;
    let service = SourceService::start(&root, &fixture).await;
    let mut binding = native_binding();
    binding.workspace_id = "codex-source-fixture".into();
    binding.binding_scope = "codex_cli".into();
    binding.conversation = Uuid::new_v4().to_string();
    binding.roles = ["worker".into()].into();
    binding.capabilities = [
        "work_claim",
        "work_submit",
        "attachment_add",
        "task_get",
        "review_context",
    ]
    .map(str::to_owned)
    .into();
    let stat = workspace.metadata().unwrap();
    binding.root_fingerprint = Digest::canonical(&(
        "checklist-cli-workspace-v1",
        &binding.root_ref,
        stat.dev().to_string(),
        stat.ino().to_string(),
    ))
    .unwrap();
    let (key, machine) = paired_material(&fixture, &binding).await;
    let identity = fixture.store.identity();
    let output = run_supervisor(json!({
        "provider":"codex", "root":root, "origin":service.origin, "ca_pem":service.ca,
        "shim":env("CHECKLIST_5B_SHIM"), "attestor_pkcs8":key, "binding":binding,
        "machine_credentials":machine, "installation":{
            "server_id":identity.server_id,"incarnation":identity.incarnation,
        },
        "project_id":PROJECT, "task_id":task, "shared":false,
        "source_instructions":std::str::from_utf8(INSTRUCTIONS).unwrap(),
    }))
    .await;
    assert!(
        output.status.success(),
        "native source capture and submit failed"
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    review_source(&fixture, &service, &task, &result).await;
}

async fn review_source(fixture: &Fixture, service: &SourceService, task: &str, result: &Value) {
    let (request, manifest, gate, revision): (String, String, String, i64) = sqlx::query_as(
        "SELECT r.id::text,r.manifest_id::text,r.gate,t.revision::bigint FROM checklist.review_requests r
         JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
         WHERE r.project_id=$1 AND r.task_id=$2",
    )
    .bind(PROJECT)
    .bind(task)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(result["manifest_id"], manifest);

    let mut reviewer_binding = native_binding();
    reviewer_binding.binding_scope = "codex_cli".into();
    reviewer_binding.native_installation = "independent-review-fixture".into();
    reviewer_binding.workspace_id = "codex-review-fixture".into();
    reviewer_binding.root_ref = "codex-review-root".into();
    reviewer_binding.root_fingerprint = Digest::hash(b"codex-review-fixture");
    reviewer_binding.roles = ["reviewer".into()].into();
    reviewer_binding.capabilities = ["work_claim".into(), "review_context".into()].into();
    reviewer_binding.conversation = Uuid::new_v4().to_string();
    let (key, machine) = approve_machine(fixture, &reviewer_binding).await;
    let reviewer = fixture.agent(&key, &machine, &reviewer_binding).await;
    let client = Server::new(&service.origin, Trust::PemRoots(service.ca.as_bytes())).unwrap();
    let session = client
        .session(&service.origin, &reviewer.access_token)
        .unwrap();
    let mut mcp = Mcp::new(session);
    let selector = json!({"task_id":task,"review_request_id":request,
        "target_manifest_id":manifest,"gate":gate});
    let mut claim = selector.clone();
    claim["phase"] = json!("review");
    claim["expected_revision"] = json!(revision);
    call(&mut mcp, "work_claim", claim).await;
    let context = call(&mut mcp, "review_context", selector).await;
    let reviewed = &context["target_manifest"]["evidence"]["source_capture"];
    for field in [
        "capture_id",
        "sha256",
        "archive_attachment_id",
        "archive_object_version",
        "archive_sha256",
    ] {
        assert!(!reviewed[field].is_null(), "missing reviewed {field}");
        assert_eq!(
            reviewed[field], result["receipt"][field],
            "reviewed {field}"
        );
    }
    assert_eq!(
        reviewed["instruction_refs"],
        json!([
            {"path":"AGENTS.md","sha256":Digest::hash(INSTRUCTIONS),
             "source_capture_id":reviewed["capture_id"],"source_sha256":reviewed["sha256"]}
        ])
    );
}

struct SourceService {
    origin: String,
    ca: String,
    _server: Child,
    edge: JoinHandle<()>,
}

impl Drop for SourceService {
    fn drop(&mut self) {
        self.edge.abort();
    }
}

impl SourceService {
    async fn start(root: &Path, fixture: &Fixture) -> Self {
        let client = TcpListener::bind("127.0.0.1:0").unwrap();
        let operator = TcpListener::bind("127.0.0.1:0").unwrap();
        let transfer = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client.local_addr().unwrap().to_string();
        let operator_addr = operator.local_addr().unwrap().to_string();
        let origin = format!("https://{client_addr}");
        let transfer_origin = format!("https://{}", transfer.local_addr().unwrap());
        let (ca, cert_file, key_file) = source_tls(root);
        let mut dsn = fixture.pool.connect_options().to_url_lossy();
        assert_eq!(dsn.host_str(), Some("127.0.0.1"));
        dsn.set_password(Some("synthetic-fixture")).unwrap();
        dsn.set_query(None);
        let garage: SocketAddr = env("CHECKLIST_TEST_S3_ADDR").parse().unwrap();
        assert!(garage.ip().is_loopback());
        let address = SourceAddress {
            client_addr: &client_addr,
            operator_addr: &operator_addr,
            origin: &origin,
            transfer_origin: &transfer_origin,
            cert_file: &cert_file,
            key_file: &key_file,
            garage,
        };
        let edge = source_edge(fixture, dsn.as_str(), &address).await;
        let mut command = source_command(root, fixture, dsn.as_str(), &address);
        drop((client, operator));
        let mut server = command
            .spawn()
            .expect("start the assembled Checklist server");
        timeout(
            Duration::from_secs(10),
            source_ready(&mut server, &origin, &ca),
        )
        .await
        .expect("assembled server readiness deadline");
        let edge = spawn_transfer_edge(transfer, edge);
        Self {
            origin,
            ca,
            _server: server,
            edge,
        }
    }
}

fn spawn_transfer_edge(
    transfer: tokio::net::TcpListener,
    edge: Arc<Edge>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok((socket, _)) = transfer.accept().await {
            edge.accept(socket);
        }
    })
}

struct SourceAddress<'a> {
    client_addr: &'a str,
    operator_addr: &'a str,
    origin: &'a str,
    transfer_origin: &'a str,
    cert_file: &'a Path,
    key_file: &'a Path,
    garage: SocketAddr,
}

fn source_tls(root: &Path) -> (String, PathBuf, PathBuf) {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let tls_key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["127.0.0.1".into()])
        .unwrap()
        .signed_by(&tls_key, &ca)
        .unwrap();
    let cert_file = private_file(root, "tls-cert", cert.pem());
    let key_file = private_file(root, "tls-key", tls_key.serialize_pem());
    (ca.pem(), cert_file, key_file)
}

async fn source_edge(fixture: &Fixture, dsn: &str, address: &SourceAddress<'_>) -> Arc<Edge> {
    let installation = fixture.store.identity();
    let authority = Authority::connect(dsn, installation.server_id, installation.incarnation, None)
        .await
        .unwrap();
    let tls = RustlsConfig::from_pem_file(address.cert_file, address.key_file)
        .await
        .unwrap();
    Arc::new(
        Edge::new(
            authority,
            address.garage,
            address.transfer_origin,
            BucketNames::new(MANAGED_BUCKET, EXPORT_BUCKET).unwrap(),
            tls.get_inner().as_ref().clone(),
        )
        .unwrap(),
    )
}

fn source_command(
    root: &Path,
    fixture: &Fixture,
    dsn: &str,
    address: &SourceAddress<'_>,
) -> Command {
    let installation = fixture.store.identity();
    let mut command = Command::new(env("CHECKLIST_3I_SERVER"));
    command
        .env_clear()
        .env("CHECKLIST_SERVER_PROFILE", "tls")
        .env("CHECKLIST_SERVER_LISTEN_ADDR", address.client_addr)
        .env(
            "CHECKLIST_SERVER_OPERATOR_LISTEN_ADDR",
            address.operator_addr,
        )
        .env("CHECKLIST_SERVER_AUTHORITY", address.client_addr)
        .env("CHECKLIST_SERVER_ORIGIN", address.origin)
        .env(
            "CHECKLIST_SERVER_SERVER_ID",
            installation.server_id.to_string(),
        )
        .env(
            "CHECKLIST_SERVER_STORE_INCARNATION",
            installation.incarnation.to_string(),
        )
        .env("CHECKLIST_SERVER_TRANSFER_ORIGIN", address.transfer_origin)
        .env("CHECKLIST_SERVER_TLS_CERTIFICATE_FILE", address.cert_file)
        .env("CHECKLIST_SERVER_TLS_KEY_FILE", address.key_file)
        .env(
            "CHECKLIST_SERVER_DATABASE_URL_FILE",
            private_file(root, "postgres", dsn),
        )
        .env(
            "CHECKLIST_SERVER_IDENTITY_KEY_FILE",
            private_file(root, "identity", encode_secret(RECOVERY_TEST_KEY)),
        )
        .env(
            "CHECKLIST_SERVER_ADMISSION_KEY_FILE",
            private_file(root, "admission", encode_secret(&[53; 32])),
        )
        .env(
            "CHECKLIST_SERVER_CURSOR_KEY_FILE",
            private_file(root, "cursor", encode_secret(&[18; 32])),
        )
        .env("CHECKLIST_SERVER_WORK_DIR", root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    configure_source_backend(&mut command, address.garage);
    transfer_profile::configure(command.as_std_mut(), installation);
    command
}

fn configure_source_backend(command: &mut Command, garage: SocketAddr) {
    command
        .env("CHECKLIST_SERVER_S3_ENDPOINT", format!("http://{garage}"))
        .env("CHECKLIST_SERVER_S3_REGION", "us-east-1")
        .env("CHECKLIST_SERVER_S3_BUCKET", MANAGED_BUCKET)
        .env("CHECKLIST_SERVER_S3_EXPORT_BUCKET", EXPORT_BUCKET)
        .env(
            "CHECKLIST_SERVER_S3_ACCESS_KEY_FILE",
            required_path("CHECKLIST_3I_S3_ACCESS_FILE"),
        )
        .env(
            "CHECKLIST_SERVER_S3_SECRET_KEY_FILE",
            required_path("CHECKLIST_3I_S3_SECRET_FILE"),
        );
}

async fn source_ready(server: &mut Child, origin: &str, ca: &str) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .tls_certs_only([reqwest::Certificate::from_pem(ca.as_bytes()).unwrap()])
        .build()
        .unwrap();
    loop {
        assert!(
            server.try_wait().unwrap().is_none(),
            "assembled server exited"
        );
        if client
            .get(format!("{origin}/healthz"))
            .send()
            .await
            .is_ok_and(|reply| reply.status().is_success())
        {
            return;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("the disposable source gate needs {name}"))
}

fn required_path(name: &str) -> PathBuf {
    std::env::var_os(name)
        .unwrap_or_else(|| panic!("the disposable source gate needs {name}"))
        .into()
}

fn private_file(root: &Path, name: &str, value: impl AsRef<[u8]>) -> PathBuf {
    let path = root.join(name);
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .unwrap()
        .write_all(value.as_ref())
        .unwrap();
    path
}
