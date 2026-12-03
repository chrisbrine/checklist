use super::{Assembly, EdgeTask, ServerProcess, put, report_binary, required_path};
use crate::identity_fixture::{Fixture, RECOVERY_TEST_KEY};
use axum_server::tls_rustls::RustlsConfig;
use checklist_domain::identity::encode_secret;
use checklist_object_operations::backend::BucketNames;
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use reqwest::{Client, StatusCode, Url};
use std::{
    env, fs,
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

struct TlsMaterial {
    ca: String,
    cert_file: PathBuf,
    key_file: PathBuf,
}

impl TlsMaterial {
    fn write(directory: &Path) -> Self {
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

struct Ports {
    client: TcpListener,
    operator: TcpListener,
    edge: tokio::net::TcpListener,
}

struct Addresses {
    client: SocketAddr,
    operator: SocketAddr,
    transfer_origin: String,
}

impl Ports {
    async fn reserve() -> Self {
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

    fn addresses(&self) -> Addresses {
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

async fn fixture_dsn(db: &Fixture) -> Url {
    let mut dsn = Url::parse(&env::var("CHECKLIST_TEST_DATABASE_URL").expect("fixture DSN"))
        .expect("parse fixture DSN");
    assert_eq!(dsn.host_str(), Some("127.0.0.1"));
    let name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&db.pool)
        .await
        .expect("fixture database name");
    assert!(name.starts_with("identity_"));
    // The disposable PostgreSQL listener uses trust. The production config
    // still requires the password slot to be populated.
    dsn.set_password(Some("synthetic-fixture")).unwrap();
    dsn.set_path(&name);
    dsn.set_query(None);
    dsn
}

async fn start_edge(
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

struct Database<'a> {
    fixture: &'a Fixture,
    dsn: &'a Url,
}

fn server_command(
    binary: PathBuf,
    directory: &Path,
    tls: &TlsMaterial,
    addresses: &Addresses,
    database: Database<'_>,
    garage: SocketAddr,
) -> Command {
    let identity = database.fixture.store.identity();
    let origin = format!("https://{}", addresses.client);
    let operator_addr = addresses.operator.to_string();
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("CHECKLIST_SERVER_PROFILE", "tls")
        .env("CHECKLIST_SERVER_LISTEN_ADDR", addresses.client.to_string())
        .env("CHECKLIST_SERVER_OPERATOR_LISTEN_ADDR", operator_addr)
        .env("CHECKLIST_SERVER_AUTHORITY", addresses.client.to_string())
        .env("CHECKLIST_SERVER_ORIGIN", origin)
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
        .env("CHECKLIST_SERVER_S3_BUCKET", "checklist-managed")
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
        )
        .env("CHECKLIST_SERVER_WORK_DIR", directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn trusted_client(ca: &str) -> Client {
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

impl Assembly {
    pub async fn start() -> Self {
        let binary = required_path("CHECKLIST_3I_SERVER");
        report_binary(&binary);
        let scratch = required_path("CHECKLIST_3I_SCRATCH");
        assert!(
            env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some(),
            "3I requires a disposable PostgreSQL fixture"
        );
        let garage: SocketAddr = env::var("CHECKLIST_TEST_S3_ADDR")
            .expect("3I requires a disposable Garage fixture")
            .parse()
            .expect("Garage fixture address");
        assert!(garage.ip().is_loopback());
        assert!(scratch.is_dir(), "3I scratch directory must already exist");

        let db = Fixture::new().await;
        let directory = scratch.join(format!("3i-{}", Uuid::new_v4()));
        fs::create_dir(&directory).expect("create a disposable 3I directory");

        let tls = TlsMaterial::write(&directory);
        let ports = Ports::reserve().await;
        let dsn = fixture_dsn(&db).await;
        let addresses = ports.addresses();
        let transfer_origin = &addresses.transfer_origin;
        let edge_task = start_edge(&db, &dsn, &tls, ports.edge, garage, transfer_origin).await;
        let mut command = server_command(
            binary,
            &directory,
            &tls,
            &addresses,
            Database {
                fixture: &db,
                dsn: &dsn,
            },
            garage,
        );
        // The production binary binds the ports. On the warm runner the gate
        // serializes port reservation to avoid a race with its own test cases.
        drop((ports.client, ports.operator));
        let ca = tls.ca;
        let client = trusted_client(&ca);
        let operator_origin = format!("http://{}", addresses.operator);
        let origin = format!("https://{}", addresses.client);
        let child = Self::start_http(&mut command, &client, &origin, &operator_origin).await;
        Self {
            db,
            directory,
            origin,
            transfer_origin: addresses.transfer_origin,
            client,
            ca,
            server_command: command,
            operator_origin,
            child,
            _edge: edge_task,
        }
    }

    pub async fn restart_http_in_place(&mut self) {
        self.stop_http();
        self.start_configured_http().await;
    }

    pub fn stop_http(&mut self) {
        self.child.stop().expect("stop the exact assembled server");
    }

    pub async fn start_http_on_recovered_primary(&mut self, mut dsn: Url, key: &[u8; 32]) {
        assert!(
            self.child.0.try_wait().unwrap().is_some(),
            "old issuer is still running"
        );
        assert_eq!(dsn.host_str(), Some("127.0.0.1"));
        dsn.set_password(Some("synthetic-fixture")).unwrap();
        dsn.set_query(None);
        let identity = self.db.store.identity();
        self.server_command
            .env(
                "CHECKLIST_SERVER_STORE_INCARNATION",
                identity.incarnation.to_string(),
            )
            .env(
                "CHECKLIST_SERVER_DATABASE_URL_FILE",
                put(&self.directory, "postgres-recovered", dsn.as_str()),
            )
            .env(
                "CHECKLIST_SERVER_ADMISSION_KEY_FILE",
                put(
                    &self.directory,
                    "fixture-admission-recovered",
                    encode_secret(key),
                ),
            );
        self.start_configured_http().await;
    }

    async fn start_configured_http(&mut self) {
        self.child = Self::start_http(
            &mut self.server_command,
            &self.client,
            &self.origin,
            &self.operator_origin,
        )
        .await;
    }

    async fn start_http(
        command: &mut Command,
        client: &Client,
        origin: &str,
        operator_origin: &str,
    ) -> ServerProcess {
        let mut child = ServerProcess(command.spawn().expect("launch the assembled server"));
        let readiness = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(1))
            .build()
            .expect("local operator readiness client");
        tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_readiness(&mut child, client, &readiness, origin, operator_origin),
        )
        .await
        .expect("assembled server readiness deadline");
        child
    }
}

async fn wait_for_readiness(
    child: &mut ServerProcess,
    client: &Client,
    operator: &Client,
    origin: &str,
    operator_origin: &str,
) {
    loop {
        assert!(
            child
                .0
                .try_wait()
                .expect("assembled process status")
                .is_none(),
            "assembled server exited before becoming ready"
        );
        let client_ready = listener_ready(client, format!("{origin}/healthz")).await;
        let operator_ready = listener_ready(operator, format!("{operator_origin}/readyz")).await;
        if client_ready && operator_ready {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn listener_ready(client: &Client, url: String) -> bool {
    client
        .get(url)
        .send()
        .await
        .is_ok_and(|reply| reply.status() == StatusCode::OK)
}
