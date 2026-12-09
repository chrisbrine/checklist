// This gate is launched by checklist-difftest. It uses only the disposable
// Garage and PostgreSQL listeners on 127.0.0.1.
mod cases;
mod native;
mod scope;

use super::{Authority, Edge};
use crate::backend::{
    self, BucketNames, Locator, Maintenance, MaintenanceEndpoint, ObjectProof, ReadRange,
    SignedTransfer, Signer, Transfer,
};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use reqwest::{Method, Response, StatusCode};
use ring::digest;
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
};
use sqlx::{
    ConnectOptions, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{net::SocketAddr, str::FromStr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{Instant, sleep},
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use uuid::Uuid;

const HOST: &str = "objects.test";
const ORIGIN: &str = "https://objects.test";
const REGION: &str = "us-east-1";
const MANAGED: &str = "checklist-managed";
const EXPORTS: &str = "checklist-exports";
// Public synthetic Garage fixtures. Do not substitute credentials from a real store.
const KEY: &str = "GK00000000000000000000002c";
const SECRET: &str = "000000000000000000000000000000000000000000000000000000000000002c";

struct Fixture {
    url: String,
    pool: PgPool,
    server_id: Uuid,
    incarnation: Uuid,
    garage: SocketAddr,
    signer: Signer,
    maintenance: Maintenance,
    raw_garage: aws_sdk_s3::Client,
    project: String,
    cert: CertificateDer<'static>,
    cert_pem: String,
    fixture_key_pem: String,
    tls: Arc<ClientConfig>,
    server: ServerConfig,
}

struct Gateway {
    address: SocketAddr,
    task: JoinHandle<()>,
    client: reqwest::Client,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Object {
    id: Uuid,
    locator: Locator,
    proof: ObjectProof,
}

struct Put {
    object: Object,
    upload: Uuid,
    locator: Locator,
    grant: SignedTransfer,
}

struct TransferRequest {
    key: Locator,
    transfer: Transfer,
    upload: Option<Uuid>,
}

impl Fixture {
    async fn create_database() -> (String, PgPool) {
        let base = env("CHECKLIST_2C_DATABASE");
        let options = PgConnectOptions::from_str(&base)
            .unwrap()
            .disable_statement_logging();
        assert_eq!(options.get_host(), "127.0.0.1");
        assert!(reqwest::Url::parse(&base).unwrap().password().is_none());
        let db = format!("fixture_{}", Uuid::new_v4().simple());
        let root = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db}")))
            .execute(&root)
            .await
            .unwrap();
        root.close().await;
        let mut url = reqwest::Url::parse(&base).unwrap();
        url.set_path(&db);
        let url = url.to_string();
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        for migration in [
            include_str!("../../../../checklist-store-core/migrations/020000_baseline.sql"),
            include_str!(
                "../../../../checklist-store-core/migrations/020001_baseline_reservations.sql"
            ),
            include_str!(
                "../../../../checklist-store-core/migrations/020002_baseline_transfers.sql"
            ),
            include_str!("../../../../checklist-store-core/migrations/020100_identity.sql"),
            include_str!("../../../../checklist-store-core/migrations/030100_projects.sql"),
            include_str!("../../../../checklist-store-core/migrations/040100_object_lifecycle.sql"),
            include_str!("../../../../checklist-store-core/migrations/040200_object_retention.sql"),
        ] {
            sqlx::raw_sql(migration).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        (url, pool)
    }

    async fn new() -> Self {
        let garage = env("CHECKLIST_2C_GARAGE").parse::<SocketAddr>().unwrap();
        assert_eq!(garage.ip().to_string(), "127.0.0.1");
        let (url, pool) = Self::create_database().await;
        let server_id = Uuid::new_v4();
        let incarnation = Uuid::new_v4();
        sqlx::query("INSERT INTO checklist.installation(server_id,incarnation,admission_mode) VALUES ($1,$2,'writable')")
            .bind(server_id).bind(incarnation).execute(&pool).await.unwrap();
        let project = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,policy_revision,
             taxonomy_revision,settings_revision,context_revision,closed_days,next_ticket_number,
             next_epic_number,next_triage_number) VALUES($1,1,'Fixture','FX','owner_only',1,1,1,1,30,1,1,1)",
        ).bind(&project).execute(&pool).await.unwrap();

        let (signer, maintenance, raw_garage) = Self::object_clients(garage, &pool);

        let CertifiedKey { cert, signing_key } =
            generate_simple_self_signed(vec![HOST.into()]).unwrap();
        let cert_pem = cert.pem();
        let fixture_key_pem = signing_key.serialize_pem();
        let cert = cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signing_key.serialize_der())),
            )
            .unwrap();
        Self {
            url,
            pool,
            server_id,
            incarnation,
            garage,
            signer,
            maintenance,
            raw_garage,
            project,
            cert,
            cert_pem,
            fixture_key_pem,
            tls: Arc::new(tls),
            server,
        }
    }

    fn object_clients(
        garage: SocketAddr,
        pool: &PgPool,
    ) -> (Signer, Maintenance, aws_sdk_s3::Client) {
        let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
        let signer = Signer::new(ORIGIN, REGION, KEY, SECRET, buckets.clone()).unwrap();
        let endpoint = format!("http://{garage}");
        let maintenance = Maintenance::new(
            MaintenanceEndpoint {
                url: &endpoint,
                region: REGION,
                key: KEY,
                secret: SECRET,
                ca: None,
            },
            buckets,
            pool.clone(),
        )
        .unwrap();
        let raw_garage = backend::maintenance_client(&endpoint, REGION, KEY, SECRET, None).unwrap();
        (signer, maintenance, raw_garage)
    }

    async fn issuer(&self) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings(id, principal, kind, generation, created_at)
                     VALUES($1,$1,'owner_device',1,clock_timestamp())",
        )
        .bind(&id)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
                     VALUES($1,$2,1,'{}')",
        )
        .bind(&self.project)
        .bind(&id)
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    async fn object(&self, body: &[u8], state: &str) -> Object {
        let object = self.reserve(body.len() as u64, hash(body), state).await;
        if state == "available" {
            self.raw_garage
                .put_object()
                .bucket(MANAGED)
                .key(object.locator.key())
                .body(body.to_vec().into())
                .send()
                .await
                .unwrap_or_else(|_| panic!("fixture seed PUT"));
        }
        object
    }

    async fn reserve(&self, bytes: u64, sha256: [u8; 32], state: &str) -> Object {
        let id = Uuid::new_v4();
        let key = format!("projects/{}/shared/file/{id}/v1/naïve + file", self.project);
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
              bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,$2,'file',1,1,$3,$4,'fixture',$5,$6,$7,clock_timestamp(),clock_timestamp())",
        ).bind(id).bind(&self.project).bind(MANAGED).bind(&key).bind(bytes as i64)
            .bind(sha256.as_slice()).bind(state).execute(&self.pool).await.unwrap();
        Object {
            id,
            locator: Locator::new(MANAGED, &key).unwrap(),
            proof: ObjectProof { bytes, sha256 },
        }
    }

    async fn put(&self, issuer: &str, bytes: u64, sha256: [u8; 32]) -> Put {
        let object = self.reserve(bytes, sha256, "reserved").await;
        let upload = Uuid::new_v4();
        let locator = Locator::new(MANAGED, &format!("staging/{upload}/naïve + file")).unwrap();
        sqlx::query("INSERT INTO checklist.uploads(id,object_id,principal,grant_generation,staging_key,expires_at,state,revision)
                     VALUES($1,$2,$3,1,$4,clock_timestamp()+interval '1 hour','reserved',1)")
            .bind(upload).bind(object.id).bind(issuer).bind(locator.key()).execute(&self.pool).await.unwrap();
        let grant = self
            .grant(
                issuer,
                &object,
                TransferRequest {
                    key: locator.clone(),
                    transfer: Transfer::Put { bytes, sha256 },
                    upload: Some(upload),
                },
                Duration::from_secs(120),
            )
            .await;
        Put {
            object,
            upload,
            locator,
            grant,
        }
    }

    async fn read(
        &self,
        issuer: &str,
        object: &Object,
        range: Option<ReadRange>,
        expiry: Duration,
    ) -> SignedTransfer {
        self.grant(
            issuer,
            object,
            TransferRequest {
                key: object.locator.clone(),
                transfer: Transfer::Get { range },
                upload: None,
            },
            expiry,
        )
        .await
    }

    async fn grant(
        &self,
        issuer: &str,
        object: &Object,
        request: TransferRequest,
        expiry: Duration,
    ) -> SignedTransfer {
        let TransferRequest {
            key,
            transfer,
            upload,
        } = request;
        let id = Uuid::new_v4();
        let signed = self
            .signer
            .sign(id, 1, key, transfer, expiry)
            .await
            .expect("fixture presigning");
        let mut hold = None;
        let (method, length, range) = match transfer {
            Transfer::Put { bytes, .. } => ("PUT", bytes, None),
            Transfer::Get { range } => {
                let id = Uuid::new_v4().to_string();
                sqlx::query(
                    "INSERT INTO checklist.storage_holds(id,project_id,object_id,revision,kind,state,expires_at)
                     VALUES($1,$2,$3,1,'transfer','active',clock_timestamp()+interval '1 hour')",
                ).bind(&id).bind(&self.project).bind(object.id).execute(&self.pool).await.unwrap();
                hold = Some(id);
                (
                    "GET",
                    range.map_or(object.proof.bytes, |r| r.end() - r.start() + 1),
                    range,
                )
            }
        };
        sqlx::query(
            "WITH time AS (SELECT clock_timestamp() AS now)
             INSERT INTO checklist.transfer_grants(id,object_id,method,source_scope,generation,locator,expected_bytes,
              range_from,range_to,hold_id,upload_id,created_at,expires_at,issuer_id,issuer_generation)
             SELECT $1,$2,$3,$4,1,$5,$6,$7,$8,$9,$10,now,now + make_interval(secs => $11),$12,1 FROM time",
        ).bind(id).bind(object.id).bind(method).bind(hash(b"fixture-scope").as_slice())
            .bind(serde_json::to_value(&signed.binding).unwrap()).bind(length as i64)
            .bind(range.map(|r| r.start() as i64)).bind(range.map(|r| r.end() as i64))
            .bind(hold).bind(upload).bind(expiry.as_secs_f64()).bind(issuer)
            .execute(&self.pool).await.unwrap();
        signed
    }

    async fn edge(&self, garage: SocketAddr, deadline: Duration) -> Gateway {
        let mut authority = Authority::connect(&self.url, self.server_id, self.incarnation, None)
            .await
            .unwrap();
        authority.shorten_deadline(deadline).unwrap();
        let edge = Arc::new(
            Edge::new(
                authority,
                garage,
                ORIGIN,
                BucketNames::new(MANAGED, EXPORTS).unwrap(),
                self.server.clone(),
            )
            .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                edge.accept(socket);
            }
        });
        Gateway {
            address,
            task,
            client: self.client(address),
        }
    }

    fn client(&self, address: SocketAddr) -> reqwest::Client {
        let cert = reqwest::Certificate::from_der(&self.cert).unwrap();
        reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(cert)
            .resolve(HOST, address)
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap()
    }

    async fn raw(&self, edge: &Gateway) -> TlsStream<TcpStream> {
        let socket = TcpStream::connect(edge.address).await.unwrap();
        TlsConnector::from(self.tls.clone())
            .connect(ServerName::try_from(HOST).unwrap(), socket)
            .await
            .unwrap()
    }

    async fn admissions(&self, grant: Option<Uuid>, live: bool) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM checklist.transfer_admissions
             WHERE (grant_id=$1 OR $1 IS NULL)
              AND (NOT $2 OR (finished_at IS NULL AND deadline > clock_timestamp()))",
        )
        .bind(grant)
        .bind(live)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn wait_admissions(&self, amount: i64) {
        let end = Instant::now() + Duration::from_secs(5);
        while self.admissions(None, true).await != amount {
            assert!(
                Instant::now() < end,
                "live admission count did not reach {amount}"
            );
            sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Gateway {
    fn request(&self, signed: &SignedTransfer, method: Method) -> reqwest::RequestBuilder {
        let mut url = signed.url.clone();
        url.set_port(Some(self.address.port())).unwrap();
        self.client
            .request(method, url)
            .headers(signed.headers.clone())
            .header("host", HOST)
    }
    async fn put(&self, grant: &SignedTransfer, body: Vec<u8>) -> Response {
        self.request(grant, Method::PUT)
            .body(body)
            .send()
            .await
            .unwrap_or_else(|_| panic!("PUT response"))
    }
    async fn get(&self, grant: &SignedTransfer) -> Response {
        self.request(grant, Method::GET)
            .send()
            .await
            .unwrap_or_else(|_| panic!("GET response"))
    }
}

fn head(grant: &SignedTransfer, method: &str, headers: &str) -> String {
    let checksum = grant
        .headers
        .get(crate::backend::CHECKSUM_HEADER)
        .map(|value| {
            format!(
                "{}: {}\r\n",
                crate::backend::CHECKSUM_HEADER,
                value.to_str().unwrap()
            )
        })
        .unwrap_or_default();
    format!(
        "{method} {}?{} HTTP/1.1\r\nHost: {HOST}\r\nx-checklist-grant: {}\r\nConnection: close\r\n{checksum}{headers}\r\n",
        grant.url.path(),
        grant.url.query().unwrap(),
        grant
            .headers
            .get("x-checklist-grant")
            .unwrap()
            .to_str()
            .unwrap(),
    )
}

async fn status(stream: &mut TlsStream<TcpStream>) -> u16 {
    let mut buf = [0u8; 512];
    let mut used = 0;
    loop {
        let count = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf[used..]))
            .await
            .expect("HTTP status deadline")
            .expect("HTTP status read");
        assert_ne!(count, 0, "EOF before HTTP status");
        used += count;
        if let Some(pos) = buf[..used].windows(2).position(|bytes| bytes == b"\r\n") {
            let line = std::str::from_utf8(&buf[..pos]).expect("HTTP status");
            return line.split_whitespace().nth(1).unwrap().parse().unwrap();
        }
    }
}

fn id(grant: &SignedTransfer) -> Uuid {
    grant
        .headers
        .get("x-checklist-grant")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

fn hash(bytes: &[u8]) -> [u8; 32] {
    digest::digest(&digest::SHA256, bytes)
        .as_ref()
        .try_into()
        .unwrap()
}

fn env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("required disposable fixture setting missing: {name}"))
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL and Garage fixtures"]
async fn local_garage_throughput() {
    let fx = Fixture::new().await;
    let issuer = fx.issuer().await;
    let gateway = fx.edge(fx.garage, Duration::from_secs(30)).await;
    let data: Vec<u8> = (0..=255).cycle().take(24 * 1024 * 1024).collect();
    let bytes = data.len();
    let upload = fx.put(&issuer, bytes as u64, hash(&data)).await;
    let started = Instant::now();
    let response = gateway.put(&upload.grant, data).await;
    let seconds = started.elapsed().as_secs_f64();
    assert_eq!(response.status(), StatusCode::OK);
    println!(
        "24 MiB PUT: {seconds:.3} s, {:.2} MB/s",
        bytes as f64 / 1_000_000.0 / seconds
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the isolated Nalgrove Garage and PostgreSQL fixtures; run the s3_backend gate"]
async fn garage_2c() {
    let suite = async {
        let fx = Fixture::new().await;
        cases::exact(&fx).await;
        cases::capacity(&fx).await;
        cases::deadline_and_revocation(&fx).await;
        cases::slow_reader(&fx).await;
        scope::portable(&fx).await;
        scope::broker_revocation(&fx).await;
        cases::prefix_lifecycle(&fx).await;
        native::verify(&fx, &env("CHECKLIST_2C_EDGE_BIN")).await;
    };
    tokio::time::timeout(Duration::from_secs(120), suite)
        .await
        .expect("2C gate exceeded 120 seconds");
}
