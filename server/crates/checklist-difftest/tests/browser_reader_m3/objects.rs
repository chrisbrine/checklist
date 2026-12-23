use super::{Fixture, PROJECT};
use checklist_api_registry::registry::ObjectServices;
use checklist_domain::identity::Digest;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    s3,
    versions::Objects,
};
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Mutex, oneshot},
    task::JoinHandle,
};
use uuid::Uuid;

const HOST: &str = "checklist-objects.nalgrove.home.arpa";
const ORIGIN: &str = "https://checklist-objects.nalgrove.home.arpa:9443";
const ADDRESS: &str = "127.0.0.91:9443";
const MANAGED: &str = "checklist-managed";
const EXPORTS: &str = "checklist-exports";
const REGION: &str = "us-east-1";
const KEY: &str = "fixture-media-key";
const SECRET: &str = "fixture-media-secret";
pub(super) const BODY: &[u8] = b"\0\0\0\x18ftypisomMATCHED browser fixture 0123456789";
const NOW: &str = "2026-12-11T00:00:00Z";

pub(super) struct BytesFixture {
    address: SocketAddr,
    pause: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
    task: JoinHandle<()>,
}

impl Drop for BytesFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl BytesFixture {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let pause = Arc::new(Mutex::new(None));
        let task = tokio::spawn(storage_listener(listener, Arc::clone(&pause)));
        Self {
            address,
            pause,
            task,
        }
    }

    pub(super) async fn pause_next_body(&self) -> oneshot::Sender<()> {
        let (resume, wait) = oneshot::channel();
        assert!(self.pause.lock().await.replace(wait).is_none());
        resume
    }

    pub(super) fn services(&self, f: &Fixture) -> ObjectServices {
        let url = format!("http://{}", self.address);
        let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
        let maintenance = Maintenance::new(
            MaintenanceEndpoint {
                url: &url,
                region: REGION,
                key: KEY,
                secret: SECRET,
                ca: None,
            },
            buckets.clone(),
            f.pool.clone(),
        )
        .unwrap();
        let signer = Signer::new(ORIGIN, REGION, KEY, SECRET, buckets.clone()).unwrap();
        let bucket = s3::connect(&url, REGION, MANAGED, KEY, SECRET).unwrap();
        let objects = Objects::new(buckets.clone(), maintenance.clone(), Some(signer.clone()));
        let maintenance = Arc::new(maintenance);
        let media = checklist_store_media_service::media_intake::MediaObjects::new(
            maintenance.clone(),
            bucket,
            buckets,
            Some(signer),
        );
        ObjectServices {
            objects: Arc::new(objects),
            maintenance,
            media: Arc::new(media),
        }
    }

    pub(super) async fn edge(&self, f: &Fixture, profile: &super::roles::Profile) -> EdgeFixture {
        let cert = rcgen::generate_simple_self_signed(vec![HOST.to_owned()]).unwrap();
        let pem = cert.cert.pem();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
            pem.as_bytes().to_vec(),
            cert.signing_key.serialize_pem().into_bytes(),
        )
        .await
        .unwrap();
        let identity = f.store.identity();
        let authority = Authority::connect(
            &profile.dsn(f),
            identity.server_id,
            identity.incarnation,
            None,
        )
        .await
        .unwrap();
        let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
        let edge = Arc::new(
            Edge::new(
                authority,
                self.address,
                ORIGIN,
                buckets,
                (*tls.get_inner()).clone(),
            )
            .unwrap(),
        );
        let listener = TcpListener::bind(ADDRESS).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(edge_listener(listener, edge));
        let client = Client::builder()
            .no_proxy()
            .http1_only()
            .resolve(HOST, addr)
            .tls_certs_only([reqwest::Certificate::from_pem(pem.as_bytes()).unwrap()])
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap();
        EdgeFixture { client, task }
    }
}

async fn storage_listener(listener: TcpListener, pause: Arc<Mutex<Option<oneshot::Receiver<()>>>>) {
    while let Ok((peer, _)) = listener.accept().await {
        let pause = pause.lock().await.take();
        tokio::spawn(serve_bytes(peer, pause));
    }
}

async fn edge_listener(listener: TcpListener, edge: Arc<Edge>) {
    while let Ok((peer, _)) = listener.accept().await {
        edge.accept(peer);
    }
}

async fn serve_bytes(mut socket: TcpStream, pause: Option<oneshot::Receiver<()>>) {
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    while !request.ends_with(b"\r\n\r\n") {
        let Ok(read @ 1..) = socket.read(&mut buffer).await else {
            return;
        };
        request.extend_from_slice(&buffer[..read]);
        if request.len() > 8192 {
            return;
        }
    }
    let text = String::from_utf8_lossy(&request);
    let lower = text.to_ascii_lowercase();
    let range = lower
        .lines()
        .find_map(|line| line.strip_prefix("range: bytes="));
    let (status, content_range, bytes) = match range {
        Some(range) => {
            let (start, end) = range.split_once('-').unwrap();
            let (start, end): (usize, usize) = (start.parse().unwrap(), end.parse().unwrap());
            (
                "206 Partial Content",
                format!("Content-Range: bytes {start}-{end}/{}\r\n", BODY.len()),
                &BODY[start..=end],
            )
        }
        None => ("200 OK", String::new(), BODY),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{content_range}Content-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    if socket.write_all(response.as_bytes()).await.is_err() {
        return;
    }
    if let Some(pause) = pause {
        let _ = pause.await;
    }
    let _ = socket.write_all(bytes).await;
}

pub(super) struct EdgeFixture {
    client: Client,
    task: JoinHandle<()>,
}

impl EdgeFixture {
    pub(super) fn request(&self, method: Method, lease: &Value) -> RequestBuilder {
        let key = &lease["transfer"];
        let mut request = self.client.request(method, key["url"].as_str().unwrap());
        for (name, value) in key["headers"].as_object().unwrap() {
            request = request.header(name, value.as_str().unwrap());
        }
        request
    }

    pub(super) fn read(&self, lease: &Value) -> RequestBuilder {
        self.request(Method::GET, lease)
    }
}

impl Drop for EdgeFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) struct Assets {
    icon: Uuid,
    media: Uuid,
}

impl Assets {
    pub(super) async fn seed(f: &Fixture) -> Self {
        let digest = Digest::hash(BODY);
        let attachment =
            insert_object(f, "attachment", Some("ticket-one"), "demo.mp4", &digest).await;
        let icon = insert_object(f, "project_icon", None, "icon.png", &digest).await;
        let media = insert_object(f, "media", None, "original.mp4", &digest).await;
        sqlx::query(
            "INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,details)
             VALUES ($1,'media-attachment',1,'ticket-one','demo.mp4','managed','available',$2,$3,
               '{\"content_type\":\"video/mp4\"}')",
        ).bind(PROJECT).bind(digest.as_bytes()).bind(BODY.len() as i64).execute(&f.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.object_references
             (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
             VALUES ($1,'attachment','media-attachment','original',$4,'ticket-one',true),
                    ($2,'project',$4,'icon',$4,NULL,true),
                    ($3,'media_item_target','target-m3','original',$4,NULL,true)",
        )
        .bind(attachment)
        .bind(icon)
        .bind(media)
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
        media_records(f, media, digest).await;
        Self { icon, media }
    }

    pub(super) fn attachment(&self, p: &str) -> Value {
        json!({
            "kind":"attachment","project_id":p,"ticket_id":"ticket-one","attachment_id":"media-attachment",
            "representation":"original","object_version":1,"sha256":Digest::hash(BODY)
        })
    }

    pub(super) fn icon(&self, p: &str) -> Value {
        json!({"kind":"project_icon", "project_id":p, "object_id":self.icon, "object_version":1,"sha256":Digest::hash(BODY)})
    }

    pub(super) fn original(&self, p: &str) -> Value {
        json!({"kind":"media_original", "project_id":p, "round_id":"round-m3", "item_id":"item-m3",
            "target_id":"target-m3", "reference_id":self.media,"object_version":1,"sha256":Digest::hash(BODY)})
    }
}

pub(super) async fn insert_object(
    f: &Fixture,
    kind: &str,
    ticket: Option<&str>,
    name: &str,
    digest: &Digest,
) -> Uuid {
    let id = Uuid::new_v4();
    let scope = ticket.map_or_else(|| "shared".to_owned(), |ticket| format!("tickets/{ticket}"));
    let key = format!("projects/{PROJECT}/{scope}/{kind}/{id}/v1/{name}");
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,object_key,
          display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,$3,$4,1,1,$5,$6,$7,$8,$9,'available',now(),now())",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(ticket)
    .bind(kind)
    .bind(MANAGED)
    .bind(key)
    .bind(name)
    .bind(BODY.len() as i64)
    .bind(digest.as_bytes())
    .execute(&f.pool)
    .await
    .unwrap();
    id
}

async fn media_records(f: &Fixture, object: Uuid, digest: Digest) {
    sqlx::query(
        "INSERT INTO checklist.media_records (id,project_id,revision,family,type_id,round_id,item_id,state,details)
         VALUES ('type-m3',$1,1,'media_review_type',NULL,NULL,NULL,NULL,$2),
                ('def-m3',$1,1,'media_review_type_revision','type-m3',NULL,NULL,NULL,$3),
                ('round-m3',$1,1,'media_round','type-m3',NULL,NULL,'draft',$4),
                ('item-m3',$1,1,'media_item',NULL,'round-m3',NULL,NULL,$5),
                ('target-m3',$1,1,'media_item_target',NULL,'round-m3','item-m3',NULL,$6),
                ('candidate-m3',$1,1,'media_candidate',NULL,'round-m3','item-m3',NULL,$7),
                ('context-m3',$1,1,'media_review_context','type-m3','round-m3',NULL,NULL,$8)",
    ).bind(PROJECT)
    .bind(json!({"created_at":NOW,"adopted_revision_id":"def-m3"}))
    .bind(json!({"created_at":NOW,"schema":{
        "schema_version":1,"id":"type-m3","name":"Media",
        "layout":{"kind":"video_compare","review_in_draft":true},
        "slots":[{"id":"video","kind":"video","required":true}],
        "fields":[{"id":"label","kind":"short_text","required":true}]
    }}))
    .bind(json!({"created_at":NOW,"type_revision_id":"def-m3","context_id":"context-m3"}))
    .bind(json!({"created_at":NOW,"draft_target_id":"target-m3"}))
    .bind(json!({"created_at":NOW,"type_revision_id":"def-m3","publication_ready":true,
        "candidate_ids":["candidate-m3"],"title":"Video","metadata":{"label":"Ready"}}))
    .bind(json!({"created_at":NOW,"slots":[{"slot_id":"video","media_kind":"video",
        "attachment_id":object,"object_id":object,"object_version":1,"size":BODY.len(),"sha256":digest}]}))
    .bind(json!({"created_at":NOW,"type_revision_id":"def-m3","kind":"snapshot","source_ids":[]}))
    .execute(&f.pool).await.unwrap();
}
