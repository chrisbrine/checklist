use super::{ProcessFiles, ServerTestChild, process_files::toml_path};
use axum::http::{StatusCode, header};
use checklist_client::transport::{Endpoint, Trust};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use std::{
    io::Read,
    net::SocketAddr,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};

fn unused_port() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

fn production_command(
    files: &ProcessFiles,
    client: SocketAddr,
    operator: SocketAddr,
    pg: SocketAddr,
    s3: SocketAddr,
) -> Command {
    let mut command = ServerTestChild::command(true);
    files.configure(&mut command, client, operator, pg, s3);
    command
        .env("CHECKLIST_TEST_SERVER_BASE_CHILD", "1")
        .env("CHECKLIST_TEST_SERVER_PRODUCTION_ENTRY", "1");
    command
}

pub(super) struct Certificate {
    pub ca: String,
    chain: String,
    key: String,
}

impl Certificate {
    pub(super) fn new() -> Self {
        Self::for_name("localhost")
    }

    fn for_name(name: &str) -> Self {
        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
        let key = KeyPair::generate().unwrap();
        let chain = CertificateParams::new(vec![name.into()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap()
            .pem();
        Self {
            ca: ca.pem(),
            chain,
            key: key.serialize_pem(),
        }
    }

    pub(super) fn configure(
        &self,
        files: &ProcessFiles,
        command: &mut Command,
        client: SocketAddr,
    ) {
        command
            .env("CHECKLIST_SERVER_PROFILE", "tls")
            .env(
                "CHECKLIST_SERVER_AUTHORITY",
                format!("localhost:{}", client.port()),
            )
            .env(
                "CHECKLIST_SERVER_TLS_CERTIFICATE_FILE",
                files.put("server.pem", &self.chain),
            )
            .env(
                "CHECKLIST_SERVER_TLS_KEY_FILE",
                files.put("server-key.pem", &self.key),
            );
    }
}

#[tokio::test]
async fn production_https_checks_chain_name_and_authority_and_rolls_certificate() {
    let files = ProcessFiles::new();
    let s3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = unused_port();
    let operator = unused_port();
    let original = Certificate::new();
    let replacement = Certificate::new();
    let wrong_name = Certificate::for_name("other.example");
    let authority = format!("localhost:{}", client.port());
    let url = format!("https://{authority}");
    let mut command = production_command(
        &files,
        client,
        operator,
        unused_port(),
        s3.local_addr().unwrap(),
    );
    original.configure(&files, &mut command, client);
    let mut child = ServerTestChild(command.spawn().unwrap());
    let first_ca = || Trust::PemRoots(original.ca.as_bytes());
    let endpoint = Endpoint::new(&url, first_ca()).unwrap();
    child.wait_endpoint(&endpoint).await;
    check_https_ingress(endpoint, &url, client, operator, &original.ca).await;
    let _expired = check_stalled_handshakes(client, &url, &original.ca).await;
    check_certificate_reload(
        &files,
        &child,
        &url,
        &original.ca,
        &replacement,
        &wrong_name,
    )
    .await;
    child.stop().await;
}

async fn check_https_ingress(
    endpoint: Endpoint,
    url: &str,
    client: SocketAddr,
    operator: SocketAddr,
    ca: &str,
) {
    assert!(
        Endpoint::new(url, Trust::Platform)
            .unwrap()
            .check_health()
            .await
            .is_err()
    );
    assert!(
        Endpoint::new(&format!("https://{client}"), Trust::PemRoots(ca.as_bytes()))
            .unwrap()
            .check_health()
            .await
            .is_err()
    );

    let trusted = super::process_files::http_client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .tls_certs_only(reqwest::Certificate::from_pem_bundle(ca.as_bytes()).unwrap())
        .build()
        .unwrap();
    let wrong_host = trusted
        .get(format!("{url}/healthz"))
        .header(header::HOST, client.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_host.status(), StatusCode::MISDIRECTED_REQUEST);
    for path in ["/health/ready", "/readyz", "/metrics", "/health/%72eady"] {
        assert_eq!(
            trusted
                .get(format!("{url}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        trusted
            .get(format!("http://{operator}/metrics"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    drop((endpoint, trusted));
}

async fn check_stalled_handshakes(client: SocketAddr, url: &str, ca: &str) -> TcpStream {
    let mut stalled = Vec::new();
    for _ in 0..96 {
        stalled.push(TcpStream::connect(client).await.unwrap());
    }
    let fresh = Endpoint::new(url, Trust::PemRoots(ca.as_bytes())).unwrap();
    timeout(Duration::from_secs(5), fresh.check_health())
        .await
        .unwrap()
        .unwrap();
    let mut expired = stalled.pop().unwrap();
    let closed = timeout(Duration::from_secs(1), expired.read(&mut [0]))
        .await
        .unwrap();
    assert!(closed.is_err() || closed.unwrap() == 0);
    drop(stalled);

    expired
}

async fn check_certificate_reload(
    files: &ProcessFiles,
    child: &ServerTestChild,
    url: &str,
    original_ca: &str,
    replacement: &Certificate,
    wrong_name: &Certificate,
) {
    files.put("server.pem", &replacement.chain);
    signal_reload(child);
    wait_log(files, "TLS certificate reload refused", 1).await;
    // Each endpoint creates its own pool so the handshake observes the current key.
    Endpoint::new(url, Trust::PemRoots(original_ca.as_bytes()))
        .unwrap()
        .check_health()
        .await
        .unwrap();

    files.put("server.pem", &wrong_name.chain);
    files.put("server-key.pem", &wrong_name.key);
    signal_reload(child);
    wait_log(files, "TLS certificate reload refused", 2).await;
    Endpoint::new(url, Trust::PemRoots(original_ca.as_bytes()))
        .unwrap()
        .check_health()
        .await
        .unwrap();

    files.put("server.pem", &replacement.chain);
    files.put("server-key.pem", &replacement.key);
    signal_reload(child);
    wait_log(files, "TLS certificate reloaded", 1).await;
    let new_ca = Trust::PemRoots(replacement.ca.as_bytes());
    Endpoint::new(url, new_ca)
        .unwrap()
        .check_health()
        .await
        .unwrap();
    assert!(
        Endpoint::new(url, Trust::PemRoots(original_ca.as_bytes()))
            .unwrap()
            .check_health()
            .await
            .is_err()
    );
}

fn signal_reload(child: &ServerTestChild) {
    assert!(
        Command::new("kill")
            .args(["-HUP", &child.0.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
}

async fn wait_log(files: &ProcessFiles, marker: &str, occurrences: usize) {
    timeout(Duration::from_secs(5), async {
        while std::fs::read_to_string(files.path("server.log"))
            .unwrap()
            .matches(marker)
            .count()
            < occurrences
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("certificate reload logged");
}

#[tokio::test]
async fn settings_take_toml_then_environment_and_reject_unsafe_dependencies_without_details() {
    let files = ProcessFiles::new();
    let client = unused_port();
    let operator = unused_port();
    let s3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3_addr = s3.local_addr().unwrap();
    let config = files.put("settings.toml", format!(
        "profile = 'private_proxy'\nlisten_addr = '0.0.0.0:0'\noperator_listen_addr = '{operator}'\n\
         authority = '{client}'\ns3_endpoint = 'http://untrusted.example:3900'\ns3_bucket = 'fixture-bucket'\n\
         database_url_file = {}\ns3_access_key_file = {}\ns3_secret_key_file = {}\n",
        toml_path(&files.put("pg-toml", format!("postgresql://fixture:fixture@{}/fixture", unused_port()))),
        toml_path(&files.put("id-toml", "fixture")),
        toml_path(&files.put("key-toml", "fixture"))
    ));
    let build_command = || {
        let mut cmd = production_command(&files, client, operator, unused_port(), s3_addr);
        for name in [
            "PROFILE",
            "OPERATOR_LISTEN_ADDR",
            "DATABASE_URL_FILE",
            "S3_BUCKET",
            "S3_ACCESS_KEY_FILE",
            "S3_SECRET_KEY_FILE",
        ] {
            cmd.env_remove(format!("CHECKLIST_SERVER_{name}"));
        }
        cmd.env("CHECKLIST_SERVER_CONFIG", &config);
        cmd
    };
    let mut child = ServerTestChild(build_command().spawn().unwrap());
    child.wait_live(&format!("http://{client}")).await;
    assert_eq!(
        super::process_files::http_client_builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{operator}/metrics"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    child.stop().await;

    check_refused_settings(&files, build_command).await;
}

async fn check_refused_settings(files: &ProcessFiles, build_command: impl Fn() -> Command) {
    let mut external_object_store = build_command();
    external_object_store.env_remove("CHECKLIST_SERVER_S3_ENDPOINT");
    startup_refuses(
        external_object_store,
        "S3 HTTPS is required outside the private dependency network",
    )
    .await;
    let mut external_db = build_command();
    external_db.env(
        "CHECKLIST_SERVER_DATABASE_URL_FILE",
        files.put(
            "bad-pg",
            "postgresql://fixture:fixture-hidden@outside.example/fixture",
        ),
    );
    startup_refuses(
        external_db,
        "a database CA file is required outside the private dependency network",
    )
    .await;
    let mut wildcard = build_command();
    wildcard.env_remove("CHECKLIST_SERVER_LISTEN_ADDR");
    startup_refuses(wildcard, "plaintext listener must bind to loopback").await;
    let mut unsafe_config = build_command();
    unsafe_config.env(
        "CHECKLIST_SERVER_S3_ENDPOINT",
        "http://fixture-hidden@outside.example:3900",
    );
    startup_refuses(unsafe_config, "invalid S3 endpoint").await;
}

async fn startup_refuses(mut command: Command, expected: &str) {
    let mut child = ServerTestChild(command.stderr(Stdio::piped()).spawn().unwrap());
    let status = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("invalid configuration refused at startup");
    assert!(!status.success());
    let mut stderr = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(stderr.contains(expected), "expected a fixed startup error");
    assert!(!stderr.contains("fixture-hidden"));
}

#[tokio::test]
async fn s3_readiness_verifies_the_endpoint_ca_and_name() {
    use axum::{Router, routing::get};
    use axum_server::tls_rustls::RustlsConfig;

    let expected = Certificate::new();
    let other = Certificate::new();
    let tls = RustlsConfig::from_pem(expected.chain.into_bytes(), expected.key.into_bytes())
        .await
        .unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let s3 = socket.local_addr().unwrap();
    let fixture = Router::new().route("/fixture-bucket", get(|| async {
        "<ListBucketResult><Name>fixture-bucket</Name><Prefix>_checklist_readiness</Prefix><MaxKeys>1</MaxKeys><IsTruncated>false</IsTruncated></ListBucketResult>"
    }));
    let service = tokio::spawn(
        axum_server::from_tcp_rustls(socket, tls)
            .unwrap()
            .serve(fixture.into_make_service()),
    );
    for (ca, name, object_available) in [
        (&expected.ca, "localhost", true),
        (&other.ca, "localhost", false),
        (&expected.ca, "127.0.0.1", false),
    ] {
        let files = ProcessFiles::new();
        let client = unused_port();
        let operator = unused_port();
        let mut command = production_command(&files, client, operator, unused_port(), s3);
        command
            .env(
                "CHECKLIST_SERVER_S3_ENDPOINT",
                format!("https://{name}:{}", s3.port()),
            )
            .env("CHECKLIST_SERVER_S3_CA_FILE", files.put("s3-ca.pem", ca));
        let mut server = ServerTestChild(command.spawn().unwrap());
        server.wait_live(&format!("http://{client}")).await;
        let admin = super::process_files::http_client_builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let ready = admin
            .get(format!("http://{operator}/readyz"))
            .send()
            .await
            .unwrap();
        assert_eq!(ready.status(), StatusCode::SERVICE_UNAVAILABLE);
        let reason = if object_available {
            "postgres_unavailable"
        } else {
            "postgres_and_object_store_unavailable"
        };
        assert!(ready.text().await.unwrap().contains(reason));
        server.stop().await;
    }
    service.abort();
}

#[tokio::test]
async fn s3_readiness_closes_overlong_chunked_reply_before_its_deadline() {
    let files = ProcessFiles::new();
    let s3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = unused_port();
    let operator = unused_port();
    let mut command = production_command(
        &files,
        client,
        operator,
        unused_port(),
        s3.local_addr().unwrap(),
    );
    let mut server = ServerTestChild(command.spawn().unwrap());
    server.wait_live(&format!("http://{client}")).await;
    let peer = async {
        let (mut socket, _) = s3.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 4096);
            request.push(socket.read_u8().await.unwrap());
        }
        assert!(request.starts_with(b"GET /fixture-bucket?"));
        assert!(
            request
                .windows(b"max-keys=1".len())
                .any(|part| part == b"max-keys=1")
        );
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4001\r\n")
            .await
            .unwrap();
        socket.write_all(&[b'x'; 16 * 1024 + 1]).await.unwrap();
        socket.write_all(b"\r\n").await.unwrap();
        let closed = timeout(Duration::from_secs(1), socket.read(&mut [0]))
            .await
            .expect("SDK closed a reply past 16 KiB");
        assert!(closed.is_err() || closed.unwrap() == 0);
    };
    let req = super::process_files::http_client_builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let (ready, ()) = timeout(Duration::from_secs(6), async {
        tokio::join!(req.get(format!("http://{operator}/readyz")).send(), peer)
    })
    .await
    .unwrap();
    let ready = ready.unwrap();
    assert_eq!(ready.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        ready
            .text()
            .await
            .unwrap()
            .contains("postgres_and_object_store_unavailable")
    );
    server.stop().await;
}
