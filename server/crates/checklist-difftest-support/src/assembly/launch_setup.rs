use super::{
    http::{EdgeTask, put, required_path},
    transfer_profile,
};
use crate::identity::{Fixture, RECOVERY_TEST_KEY};
use axum_server::tls_rustls::RustlsConfig;
use checklist_domain::identity::encode_secret;
use checklist_object_operations::backend::BucketNames;
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use reqwest::{Client, Url};
use sqlx::ConnectOptions;
use std::{
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

pub(super) struct TlsMaterial {
    pub(super) ca: String,
    pub(super) cert_file: PathBuf,
    pub(super) key_file: PathBuf,
}

impl TlsMaterial {
    pub(super) fn write(directory: &Path) -> Self {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let certificate_authority =
            CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap())
                .expect("create synthetic TLS root");
        let key = KeyPair::generate().expect("create synthetic server key");
        let cert = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &certificate_authority)
            .expect("sign disposable server certificate");
        let ca = certificate_authority.pem();
        let cert_file = put(directory, "tls-cert.pem", cert.pem());
        let key_file = put(directory, "tls-key.pem", key.serialize_pem());
        Self {
            ca,
            cert_file,
            key_file,
        }
    }
}

pub(super) struct Ports {
    pub(super) client: TcpListener,
    pub(super) operator: TcpListener,
    pub(super) edge: tokio::net::TcpListener,
}

pub(super) struct Addresses {
    pub(super) client: SocketAddr,
    pub(super) operator: SocketAddr,
    pub(super) transfer_origin: String,
}

impl Ports {
    pub(super) async fn reserve() -> Self {
        let client = TcpListener::bind("127.0.0.1:0").expect("reserve a loopback client port");
        let operator = TcpListener::bind("127.0.0.1:0").expect("reserve a loopback operator port");
        let edge = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("reserve a separate disposable transfer listener");
        Self {
            client,
            operator,
            edge,
        }
    }

    pub(super) fn addresses(&self) -> Addresses {
        Addresses {
            client: self.client.local_addr().expect("loopback client address"),
            operator: self
                .operator
                .local_addr()
                .expect("loopback operator address"),
            transfer_origin: format!("https://{}", self.edge.local_addr().unwrap()),
        }
    }
}

pub(super) fn fixture_dsn(db: &Fixture) -> Url {
    let mut dsn = db.pool.connect_options().to_url_lossy();
    assert_eq!(dsn.host_str(), Some("127.0.0.1"));
    assert!(dsn.path().starts_with("/identity_"));
    dsn.set_password(Some("synthetic-fixture")).unwrap();
    dsn.set_query(None);
    dsn
}

pub(super) async fn start_edge(
    db: &Fixture,
    dsn: &Url,
    tls: &TlsMaterial,
    edge_listener: tokio::net::TcpListener,
    garage: SocketAddr,
    transfer_origin: &str,
) -> EdgeTask {
    let identity = db.store.identity();
    let authority =
        Authority::connect(dsn.as_str(), identity.server_id, identity.incarnation, None)
            .await
            .expect("production edge authority in the disposable database");
    let config = RustlsConfig::from_pem_file(&tls.cert_file, &tls.key_file)
        .await
        .expect("fixture edge TLS");
    let buckets = BucketNames::new("checklist-managed", "checklist-exports").unwrap();
    let edge = Arc::new(
        Edge::new(
            authority,
            garage,
            transfer_origin,
            buckets,
            config.get_inner().as_ref().clone(),
        )
        .expect("production transfer edge"),
    );
    EdgeTask(tokio::spawn(async move {
        while let Ok((socket, _)) = edge_listener.accept().await {
            edge.accept(socket);
        }
    }))
}

pub(super) struct Database<'a> {
    pub(super) fixture: &'a Fixture,
    pub(super) dsn: &'a Url,
}

pub(super) fn server_command(
    binary: PathBuf,
    directory: &Path,
    tls: &TlsMaterial,
    addresses: &Addresses,
    database: Database<'_>,
    garage: SocketAddr,
) -> Command {
    let identity = database.fixture.store.identity();
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("CHECKLIST_SERVER_PROFILE", "tls")
        .env("CHECKLIST_SERVER_LISTEN_ADDR", addresses.client.to_string())
        .env(
            "CHECKLIST_SERVER_OPERATOR_LISTEN_ADDR",
            addresses.operator.to_string(),
        )
        .env("CHECKLIST_SERVER_AUTHORITY", addresses.client.to_string())
        .env(
            "CHECKLIST_SERVER_ORIGIN",
            format!("https://{}", addresses.client),
        )
        .env("CHECKLIST_SERVER_SERVER_ID", identity.server_id.to_string())
        .env(
            "CHECKLIST_SERVER_STORE_INCARNATION",
            identity.incarnation.to_string(),
        )
        .env(
            "CHECKLIST_SERVER_TRANSFER_ORIGIN",
            &addresses.transfer_origin,
        )
        .env("CHECKLIST_SERVER_TLS_CERTIFICATE_FILE", &tls.cert_file)
        .env("CHECKLIST_SERVER_TLS_KEY_FILE", &tls.key_file)
        .env(
            "CHECKLIST_SERVER_DATABASE_URL_FILE",
            put(directory, "postgres", database.dsn.as_str()),
        )
        .env("CHECKLIST_SERVER_S3_ENDPOINT", format!("http://{garage}"))
        .env("CHECKLIST_SERVER_S3_REGION", "us-east-1")
        .env("CHECKLIST_SERVER_S3_BUCKET", "checklist-managed")
        .env("CHECKLIST_SERVER_S3_EXPORT_BUCKET", "checklist-exports")
        .env("CHECKLIST_SERVER_WORK_DIR", directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_server_keys(&mut command, directory);
    transfer_profile::configure(&mut command, identity);
    command
}

fn apply_server_keys(command: &mut Command, directory: &Path) {
    command
        .env(
            "CHECKLIST_SERVER_S3_ACCESS_KEY_FILE",
            required_path("CHECKLIST_3I_S3_ACCESS_FILE"),
        )
        .env(
            "CHECKLIST_SERVER_S3_SECRET_KEY_FILE",
            required_path("CHECKLIST_3I_S3_SECRET_FILE"),
        )
        .env(
            "CHECKLIST_SERVER_IDENTITY_KEY_FILE",
            put(
                directory,
                "fixture-identity",
                encode_secret(RECOVERY_TEST_KEY),
            ),
        )
        .env(
            "CHECKLIST_SERVER_ADMISSION_KEY_FILE",
            put(directory, "fixture-admission", encode_secret(&[53; 32])),
        )
        .env(
            "CHECKLIST_SERVER_CURSOR_KEY_FILE",
            put(directory, "fixture-cursor", encode_secret(&[18; 32])),
        );
}

pub(super) fn trusted_client(ca: &str) -> Client {
    Client::builder()
        .tls_certs_only([reqwest::Certificate::from_pem(ca.as_bytes()).expect("fixture CA")])
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(2))
        .read_timeout(Duration::from_secs(25))
        .build()
        .expect("create trusted test HTTPS client")
}
