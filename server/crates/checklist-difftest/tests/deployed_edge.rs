//! Opt-in wire checks for an authorized, isolated deployed listener.

use reqwest::{Certificate, Client, Method, StatusCode, Url, redirect::Policy, tls::Version};
use serde_json::Value;
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    net::{IpAddr, SocketAddr},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    time::timeout,
};

const TARGET: &str = "CHECKLIST_DEPLOYED_EDGE_TARGET";
const FIXTURE_BYTES: &[u8] = b"Checklist deployed edge fixture\n";
const PROBE_PATH: &str = "/v1/service?probe=1";
const LIMIT: Duration = Duration::from_secs(12);

struct Target {
    origin: Url,
    address: SocketAddr,
    ca_file: String,
    grants: Value,
}

impl Target {
    fn load() -> Option<Self> {
        let path = env::var_os(TARGET)?;
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| file.take(16_385).read_to_end(&mut bytes))
            .expect("read isolated deployed edge fixture");
        assert!(bytes.len() <= 16_384, "deployed edge fixture too large");
        let grants: Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("invalid deployed edge fixture JSON"));
        let origin = Url::parse(field(&grants, "origin")).expect("invalid fixture origin");
        assert!(
            origin.scheme() == "https"
                && origin.path() == "/"
                && origin.query().is_none()
                && origin.fragment().is_none()
                && origin.username().is_empty()
                && origin.password().is_none(),
            "expected an HTTPS origin"
        );
        let host = origin.host_str().expect("fixture DNS name missing");
        assert!(host.parse::<IpAddr>().is_err(), "fixture needs a DNS name");
        let address = SocketAddr::new(
            field(&grants, "ip").parse().expect("invalid fixture IP"),
            origin
                .port_or_known_default()
                .expect("fixture port missing"),
        );
        Some(Self {
            origin,
            address,
            ca_file: field(&grants, "ca_file").to_owned(),
            grants,
        })
    }

    fn host(&self) -> &str {
        self.origin.host_str().expect("validated fixture DNS name")
    }

    fn client(&self) -> Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let pem = fs::read(&self.ca_file).expect("read fixture CA");
        let ca = Certificate::from_pem_bundle(&pem).expect("invalid fixture CA");
        Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .tls_certs_only(ca)
            .min_tls_version(Version::TLS_1_3)
            .http1_only()
            .resolve(self.host(), self.address)
            .timeout(LIMIT)
            .build()
            .expect("build deployed edge client")
    }

    fn url(&self, name: &str) -> Url {
        let url = Url::parse(field(&self.grants[name], "url")).expect("invalid grant URL");
        assert!(
            url.origin() == self.origin.origin()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.query_pairs().any(|(key, _)| key == "X-Amz-Signature"),
            "grant must be signed for the deployed fixture origin"
        );
        url
    }

    async fn transfer(&self, client: &Client, name: &str, method: Method) -> reqwest::Response {
        let mut request = client.request(method.clone(), self.url(name));
        let headers = self.grants[name]["headers"]
            .as_object()
            .expect("fixture grant headers missing");
        for (name, value) in headers {
            assert!(
                matches!(
                    name.as_str(),
                    "x-checklist-grant" | "x-amz-checksum-sha256" | "content-length"
                ),
                "unexpected fixture grant header"
            );
            request = request.header(name, value.as_str().expect("invalid grant header"));
        }
        if method == Method::PUT {
            request = request.body(FIXTURE_BYTES);
        }
        request
            .send()
            .await
            .unwrap_or_else(|_| panic!("deployed {name} request failed"))
    }

    fn plaintext_request(&self) -> String {
        let authority = self.origin.authority();
        format!("GET {PROBE_PATH} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n")
    }
}

fn field<'a>(record: &'a Value, key: &str) -> &'a str {
    record[key]
        .as_str()
        .unwrap_or_else(|| panic!("fixture field {key} missing"))
}

#[tokio::test]
async fn deployed_object_listener() {
    let Some(target) = Target::load() else {
        println!("Skipped deployed edge wire checks because {TARGET} is unset");
        return;
    };
    let client = target.client();
    check_transfers(&target, &client).await;
    check_routes(&target, &client).await;
    check_plaintext(&target).await;
    check_sni(&target).await;
    check_quic(&target).await;
}

async fn check_transfers(target: &Target, client: &Client) {
    let get = target.transfer(client, "get", Method::GET).await;
    assert_eq!(get.status(), StatusCode::OK, "signed GET");
    assert_eq!(get.content_length(), Some(FIXTURE_BYTES.len() as u64));
    let bytes = get
        .bytes()
        .await
        .unwrap_or_else(|_| panic!("read deployed GET response"));
    assert!(bytes.as_ref() == FIXTURE_BYTES, "wrong deployed GET bytes");
    let put = target.transfer(client, "put", Method::PUT).await;
    assert_eq!(put.status(), StatusCode::OK, "signed staging PUT");
    assert_eq!(put.content_length(), Some(0));
    assert!(
        target.url("get").path() == target.url("expired_get").path(),
        "the expired grant must refer to the same retained object"
    );
    let grant_id = |name: &str| {
        let value = field(&target.grants[name]["headers"], "x-checklist-grant");
        uuid::Uuid::parse_str(value).expect("invalid fixture grant ID")
    };
    assert!(
        grant_id("get") != grant_id("expired_get"),
        "expected a separate expired grant"
    );
    let expired = target.transfer(client, "expired_get", Method::GET).await;
    assert_eq!(expired.status(), StatusCode::FORBIDDEN, "expired grant");
}

async fn check_routes(target: &Target, client: &Client) {
    let api = target.origin.join(PROBE_PATH).expect("valid API probe URL");
    let mut unsigned_get = target.url("get");
    unsigned_get.set_query(Some("probe=1"));
    for (name, url) in [("API", api), ("unsigned S3", unsigned_get)] {
        let response = client
            .get(url)
            .send()
            .await
            .unwrap_or_else(|_| panic!("deployed {name} refusal request failed"));
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name} route");
        assert_eq!(response.content_length(), Some(0), "{name} route");
    }
}

async fn check_plaintext(target: &Target) {
    let refused = timeout(LIMIT, async {
        let mut stream = TcpStream::connect(target.address)
            .await
            .expect("connect for cleartext check");
        stream
            .write_all(target.plaintext_request().as_bytes())
            .await?;
        stream.read(&mut [0]).await
    })
    .await
    .expect("cleartext check timed out");
    match refused {
        Ok(n) => assert_eq!(n, 0, "object listener answered cleartext HTTP"),
        Err(error) => assert!(matches!(
            error.kind(),
            io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
        )),
    }
}

async fn sni_response(target: &Target, name: &str) -> Vec<u8> {
    let mut process = Command::new("openssl")
        .args([
            "s_client",
            "-quiet",
            "-connect",
            &target.address.to_string(),
            "-servername",
            name,
            "-verify_hostname",
            target.host(),
            "-verify_return_error",
            "-CAfile",
            &target.ca_file,
            "-tls1_3",
            "-alpn",
            "http/1.1",
        ])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start OpenSSL SNI probe");
    let mut stdin = process.stdin.take().expect("open SNI probe input");
    timeout(LIMIT, async {
        stdin
            .write_all(target.plaintext_request().as_bytes())
            .await
            .expect("write SNI probe request");
        drop(stdin);
        process
            .wait_with_output()
            .await
            .expect("read SNI probe")
            .stdout
    })
    .await
    .expect("SNI probe timed out")
}

async fn check_sni(target: &Target) {
    let correct = sni_response(target, target.host()).await;
    assert!(correct.starts_with(b"HTTP/1.1 403 "), "SNI control failed");
    let wrong = sni_response(target, "wrong-sni.invalid").await;
    assert!(wrong.is_empty(), "object listener answered with wrong SNI");
}

async fn check_quic(target: &Target) {
    let version = Command::new("curl")
        .args(["--disable", "--version"])
        .kill_on_drop(true)
        .output();
    let version = timeout(LIMIT, version)
        .await
        .expect("curl version check timed out")
        .expect("start curl");
    assert!(
        version.status.success()
            && String::from_utf8_lossy(&version.stdout)
                .lines()
                .any(|line| line.starts_with("Features:")
                    && line.split_whitespace().any(|f| f == "HTTP3")),
        "deployed QUIC check requires an HTTP/3-capable curl"
    );
    let ip = match target.address.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let resolve = format!("{}:{}:{ip}", target.host(), target.address.port());
    let status = Command::new("curl")
        .args([
            "--disable",
            "--http3-only",
            "--noproxy",
            "*",
            "--max-time",
            "8",
            "--resolve",
            &resolve,
            "--cacert",
            &target.ca_file,
            target.origin.as_str(),
        ])
        .kill_on_drop(true)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let status = timeout(LIMIT, status)
        .await
        .expect("QUIC probe exceeded its process deadline")
        .expect("start QUIC probe");
    assert!(
        matches!(status.code(), Some(7 | 28)),
        "QUIC was not refused: {status}"
    );
}
