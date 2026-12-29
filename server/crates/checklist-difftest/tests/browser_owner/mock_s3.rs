//! Minimal in-process axum S3 mock for CL-1034 real transfer-edge upload tests.
use super::Fixture;
use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::head,
};
use checklist_api_registry::registry::ObjectServices;
use checklist_domain::identity::Digest;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer, checksum},
    s3,
    versions::Objects,
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

pub(super) const EDGE_ORIGIN: &str = "https://checklist-objects.nalgrove.home.arpa:9443";
pub(super) const MANAGED: &str = "checklist-managed";
pub(super) const EXPORTS: &str = "checklist-exports";
const REGION: &str = "us-east-1";
const S3_KEY: &str = "fixture-media-key";
const S3_SECRET: &str = "fixture-media-secret";

type StoreMap = Arc<Mutex<HashMap<String, (Vec<u8>, String, String)>>>;

pub(super) struct MockS3Server {
    pub(super) addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Drop for MockS3Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockS3Server {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let store: StoreMap = Arc::new(Mutex::new(HashMap::new()));
        let app = Router::new()
            .route(&format!("/{MANAGED}"), head(|| async { StatusCode::OK }))
            .route(&format!("/{MANAGED}/"), head(|| async { StatusCode::OK }))
            .route(
                &format!("/{MANAGED}/{{*key}}"),
                head(handle_head).get(handle_get).put(handle_put).delete(handle_delete),
            )
            .with_state(store);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { addr, task }
    }

    pub(super) fn services(&self, f: &Fixture) -> ObjectServices {
        let url = format!("http://{}", self.addr);
        let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
        let maintenance = Maintenance::new(
            MaintenanceEndpoint { url: &url, region: REGION, key: S3_KEY, secret: S3_SECRET, ca: None },
            buckets.clone(),
            f.pool.clone(),
        )
        .unwrap();
        let signer = Signer::new(EDGE_ORIGIN, REGION, S3_KEY, S3_SECRET, buckets.clone()).unwrap();
        let bucket = s3::connect(&url, REGION, MANAGED, S3_KEY, S3_SECRET).unwrap();
        let objects = Objects::new(buckets.clone(), maintenance.clone(), Some(signer.clone()));
        let maintenance = Arc::new(maintenance);
        let media = checklist_store_media_service::media_intake::MediaObjects::new(
            maintenance.clone(),
            bucket,
            buckets,
            Some(signer),
        );
        ObjectServices { objects: Arc::new(objects), maintenance, media: Arc::new(media) }
    }
}

fn read_object(store: &StoreMap, key: &str, include_body: bool) -> Response {
    let guard = store.lock().unwrap();
    let Some((data, etag, _sha)) = guard.get(key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, HeaderValue::from_str(etag).unwrap());
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_str(&data.len().to_string()).unwrap());
    if include_body {
        (StatusCode::OK, headers, data.clone()).into_response()
    } else {
        (StatusCode::OK, headers).into_response()
    }
}

async fn handle_head(State(store): State<StoreMap>, Path(key): Path<String>) -> Response {
    read_object(&store, &key, false)
}

async fn handle_get(State(store): State<StoreMap>, Path(key): Path<String>) -> Response {
    read_object(&store, &key, true)
}

async fn handle_delete(State(store): State<StoreMap>, Path(key): Path<String>) -> Response {
    store.lock().unwrap().remove(&key);
    StatusCode::NO_CONTENT.into_response()
}

async fn handle_put(
    State(store): State<StoreMap>,
    Path(key): Path<String>,
    req_headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut guard = store.lock().unwrap();
    if let Some(copy_src) = req_headers.get("x-amz-copy-source").and_then(|v| v.to_str().ok()) {
        let trimmed = copy_src.trim_start_matches('/');
        let rel = trimmed.strip_prefix(&format!("{MANAGED}/")).unwrap_or(trimmed);
        let decoded = rel.replace("%2F", "/").replace("%2f", "/");
        let Some((data, etag, sha)) = guard.get(&decoded).cloned() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        guard.insert(key, (data, etag.clone(), sha));
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CopyObjectResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><ETag>{}</ETag><LastModified>2026-12-01T00:00:00.000Z</LastModified></CopyObjectResult>",
            etag.replace('"', "&quot;")
        );
        return (StatusCode::OK, [(header::CONTENT_TYPE, "application/xml")], xml).into_response();
    }
    let digest = Digest::hash(&body);
    let sha = checksum(digest.as_bytes().try_into().unwrap());
    let etag = format!("\"etag-{}\"", body.len());
    guard.insert(key, (body.to_vec(), etag.clone(), sha.clone()));
    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
    headers.insert(HeaderName::from_static("x-amz-checksum-sha256"), HeaderValue::from_str(&sha).unwrap());
    headers.insert(HeaderName::from_static("x-amz-checksum-type"), HeaderValue::from_static("FULL_OBJECT"));
    (StatusCode::OK, headers).into_response()
}
