use crate::identity_fixture::{Fixture, PROJECT};
use axum_server::tls_rustls::RustlsConfig;
use checklist_domain::identity::Digest;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, SignedTransfer, Signer},
    backups::ExactStorage,
    reads::{Read, Representation},
    uploads::{CommitOutcome, Reserve, Upload},
    versions::{Issuer, Kind, Objects},
};
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use reqwest::{Method, StatusCode};
use sqlx::ConnectOptions;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

const HOST: &str = "source-objects.example";
const ORIGIN: &str = "https://source-objects.example";

pub(super) struct Gateway {
    pub(super) objects: Arc<Objects>,
    pub(super) maintenance: Maintenance,
    client: reqwest::Client,
    port: u16,
    task: JoinHandle<()>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Gateway {
    pub(super) async fn start(fixture: &Fixture) -> Self {
        let address: std::net::SocketAddr = std::env::var("CHECKLIST_TEST_S3_ADDR")
            .unwrap()
            .parse()
            .unwrap();
        assert!(address.ip().is_loopback());
        let names = BucketNames::new(constant("MANAGED"), constant("EXPORTS")).unwrap();
        let maintenance = Maintenance::new(
            MaintenanceEndpoint {
                url: &format!("http://{address}"),
                region: "us-east-1",
                key: constant("KEY"),
                secret: constant("SECRET"),
                ca: None,
            },
            names.clone(),
            fixture.pool.clone(),
        )
        .unwrap();
        let signer = Signer::new(
            ORIGIN,
            "us-east-1",
            constant("KEY"),
            constant("SECRET"),
            names.clone(),
        )
        .unwrap();
        let objects = Arc::new(Objects::new(
            names.clone(),
            maintenance.clone(),
            Some(signer),
        ));
        let (client, port, task) = start_transfer_edge(fixture, address, names).await;
        Self {
            objects,
            maintenance,
            client,
            port,
            task,
        }
    }

    async fn exchange(
        &self,
        grant: SignedTransfer,
        method: Method,
        body: Vec<u8>,
    ) -> reqwest::Response {
        let mut url = grant.url;
        url.set_port(Some(self.port)).unwrap();
        let request = self
            .client
            .request(method.clone(), url)
            .header("host", HOST)
            .headers(grant.headers);
        let request = if method == Method::PUT {
            request.body(body)
        } else {
            request
        };
        request
            .send()
            .await
            .unwrap_or_else(|_| panic!("exact fixture transfer failed"))
    }

    pub(super) async fn put(
        &self,
        fixture: &Fixture,
        session: &str,
        task: &str,
        archive: &[u8],
        exact: bool,
    ) -> Upload {
        self.put_kind(fixture, session, task, archive, Some(exact))
            .await
    }

    pub(super) async fn put_approval_target(
        &self,
        fixture: &Fixture,
        session: &str,
        task: &str,
        bytes: &[u8],
    ) -> Upload {
        self.put_kind(fixture, session, task, bytes, None).await
    }

    /// Seed the completed edge transfer, then run the ordinary upload commit.
    pub(super) async fn put_staged_capture(
        &self,
        fixture: &Fixture,
        session: &str,
        task: &str,
        archive: &[u8],
    ) -> Upload {
        let issuer = Issuer {
            id: session,
            owner: false,
            capability: "attachment_add",
            write: true,
        };
        let (upload, grant) = self.reserve(fixture, &issuer, task, archive, true).await;
        let address = std::env::var("CHECKLIST_TEST_S3_ADDR").unwrap();
        let storage = ExactStorage::connect(
            &format!("http://{address}"),
            "us-east-1",
            constant("KEY"),
            constant("SECRET"),
            None,
            constant("MANAGED"),
        )
        .unwrap();
        storage
            .upload_bytes(&grant.binding.locator, archive)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.transfer_admissions
                 (id,grant_id,started_at,deadline,finished_at,edge_ended_at,proxy_ended_at)
             SELECT $1,id,now(),now()+interval '1 minute',now(),now(),now()
             FROM checklist.transfer_grants WHERE upload_id=$2",
        )
        .bind(Uuid::new_v4())
        .bind(upload.upload_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
        self.commit_upload(fixture, &issuer, upload, true).await
    }

    async fn put_kind(
        &self,
        fixture: &Fixture,
        session: &str,
        task: &str,
        archive: &[u8],
        source: Option<bool>,
    ) -> Upload {
        let exact = source.unwrap_or(true);
        let issuer = Issuer {
            id: session,
            owner: false,
            capability: "attachment_add",
            write: true,
        };
        let (upload, grant) = self
            .reserve(fixture, &issuer, task, archive, source.is_some())
            .await;
        let mut body = archive.to_vec();
        if !exact {
            body[0] ^= 1;
        }
        let response = self.exchange(grant, Method::PUT, body).await;
        if exact {
            assert_eq!(response.status(), StatusCode::OK);
        } else {
            assert!(!response.status().is_success());
        }
        await_transfer(fixture, upload.upload_id).await;
        self.commit_upload(fixture, &issuer, upload, exact).await
    }

    async fn reserve(
        &self,
        fixture: &Fixture,
        issuer: &Issuer<'_>,
        task: &str,
        archive: &[u8],
        source: bool,
    ) -> (Upload, SignedTransfer) {
        let mut db = fixture.pool.begin().await.unwrap();
        let upload = self
            .objects
            .reserve(
                &mut db,
                PROJECT,
                issuer,
                &Reserve {
                    task_id: Some(task.into()),
                    kind: if source {
                        Kind::SourceCapture
                    } else {
                        Kind::Attachment
                    },
                    object_series_id: None,
                    expected_object_id: None,
                    name: if source {
                        "source.checklist"
                    } else {
                        "target.txt"
                    }
                    .into(),
                    size: archive.len() as u64,
                    sha256: Digest::hash(archive).to_string(),
                },
            )
            .await
            .unwrap();
        let (grant, _) = self
            .objects
            .upload_handle(&mut db, PROJECT, issuer, upload.upload_id)
            .await
            .unwrap()
            .expect("qualified fixture edge");
        db.commit().await.unwrap();
        (upload, grant)
    }

    async fn commit_upload(
        &self,
        fixture: &Fixture,
        issuer: &Issuer<'_>,
        upload: Upload,
        exact: bool,
    ) -> Upload {
        let command = Uuid::new_v4();
        let mut db = fixture.pool.begin().await.unwrap();
        self.objects
            .claim_commit(&mut db, PROJECT, issuer, upload.upload_id, command)
            .await
            .unwrap();
        let plan = self
            .objects
            .prepare_commit(&mut db, PROJECT, issuer, upload.upload_id, command)
            .await
            .unwrap();
        db.commit().await.unwrap();
        let copy = self.objects.copy(&plan).await.unwrap();
        assert_eq!(copy.verified(), exact);
        let mut db = fixture.pool.begin().await.unwrap();
        let result = self
            .objects
            .finish_commit(&mut db, PROJECT, issuer, copy)
            .await
            .unwrap();
        db.commit().await.unwrap();
        match (exact, result) {
            (true, CommitOutcome::Published(result)) => result,
            (false, CommitOutcome::Rejected(_)) => upload,
            _ => panic!("upload must publish only the exact bytes"),
        }
    }

    pub(super) async fn read(
        &self,
        fixture: &Fixture,
        session: &str,
        source: &serde_json::Value,
    ) -> Vec<u8> {
        let issuer = Issuer {
            id: session,
            owner: false,
            capability: "attachment_read",
            write: false,
        };
        let mut db = fixture.pool.begin().await.unwrap();
        let lease = self
            .objects
            .lease(
                &mut db,
                PROJECT,
                &issuer,
                &Read {
                    attachment_id: source["archive_attachment_id"].as_str().unwrap().into(),
                    representation: Representation::Original,
                    object_version: source["archive_object_version"].as_i64(),
                    offset: Some(0),
                    length: source["bytes"].as_u64(), stream_whole: false,
                },
            )
            .await
            .unwrap();
        let (grant, _, _) = self
            .objects
            .read_handle(&mut db, PROJECT, &issuer, &lease)
            .await
            .unwrap()
            .unwrap();
        db.commit().await.unwrap();
        let response = self.exchange(grant, Method::GET, Vec::new()).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        response.bytes().await.unwrap().to_vec()
    }
}

async fn await_transfer(fixture: &Fixture, upload_id: Uuid) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions a
             JOIN checklist.transfer_grants g ON g.id=a.grant_id
             WHERE g.upload_id=$1 AND a.finished_at IS NULL AND a.deadline > clock_timestamp())",
        )
        .bind(upload_id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        if !active {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "transfer should finish"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn start_transfer_edge(
    fixture: &Fixture,
    address: std::net::SocketAddr,
    names: BucketNames,
) -> (reqwest::Client, u16, JoinHandle<()>) {
    let cert = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
    let pem = cert.cert.pem();
    let mut tls = RustlsConfig::from_pem(
        pem.as_bytes().to_vec(),
        cert.signing_key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap()
    .get_inner()
    .as_ref()
    .clone();
    tls.alpn_protocols.clear();
    let installation = fixture.store.identity();
    let connection = fixture.pool.connect_options().to_url_lossy();
    let authority = Authority::connect(
        connection.as_str(),
        installation.server_id,
        installation.incarnation,
        None,
    )
    .await
    .unwrap();
    let edge = Arc::new(Edge::new(authority, address, ORIGIN, names, tls).unwrap());
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((socket, _)) = socket.accept().await {
            edge.accept(socket);
        }
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).unwrap())
        .resolve(HOST, addr)
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    (client, addr.port(), task)
}
/// Serve the exact missing-key response without deleting the Garage fixture.
pub(super) async fn missing_archive(
    fixture: &Fixture,
    object: Uuid,
) -> (Maintenance, JoinHandle<()>, Arc<AtomicUsize>) {
    let (bucket, key): (String, String) = sqlx::query_as(
        "SELECT bucket,object_key FROM checklist.objects WHERE id=$1 AND state='available'",
    )
    .bind(object)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let path = format!("/{bucket}/{key}");
    let requests = Arc::new(AtomicUsize::new(0));
    let hits = requests.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| async move {
        assert_eq!(request.method(), Method::GET);
        assert_eq!(request.uri().path(), path);
        hits.fetch_add(1, Ordering::Relaxed);
        (
            StatusCode::NOT_FOUND,
            [("content-type", "application/xml")],
            "<Error><Code>NoSuchKey</Code><Message>Missing fixture archive</Message></Error>",
        )
    });
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: &format!("http://{address}"),
            region: "us-east-1",
            key: constant("KEY"),
            secret: constant("SECRET"),
            ca: None,
        },
        BucketNames::new(constant("MANAGED"), constant("EXPORTS")).unwrap(),
        fixture.pool.clone(),
    )
    .unwrap();
    (maintenance, task, requests)
}

fn constant(name: &str) -> &'static str {
    include_str!("../../../checklist-transfer-edge/src/transfer_edge/qualification/mod.rs")
        .lines()
        .find_map(|line| {
            line.strip_prefix("const ")?
                .strip_prefix(name)?
                .strip_prefix(": &str = \"")?
                .strip_suffix("\";")
        })
        .expect("known synthetic fixture constant")
}
