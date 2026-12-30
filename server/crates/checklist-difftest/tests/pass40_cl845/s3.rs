//! In-process HTTP S3 stub supporting GET, HEAD, PUT, CopyObject, and DELETE
//! for end-to-end cleanup reconciliation in Pass 40 (CL-845).

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use checklist_object_operations::backups::ExactStorage;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(crate) const MANAGED_BUCKET: &str = "managed";
pub(crate) const RECOVERY_BUCKET: &str = "recovery";
type ObjectStoreMap = Arc<Mutex<HashMap<String, Vec<u8>>>>;

pub(crate) struct TestS3 {
    origin: String,
    objects: ObjectStoreMap,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestS3 {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TestS3 {
    pub(crate) async fn start() -> Self {
        let objects = Arc::new(Mutex::new(HashMap::new()));
        let app = axum::Router::new()
            .fallback(handle_s3)
            .with_state(objects.clone());
        let (origin, handle) = crate::suite_pass40_cl845::s3_loopback::serve(app).await;
        Self {
            origin,
            objects,
            handle,
        }
    }

    pub(crate) fn storage(&self, bucket: &str) -> ExactStorage {
        ExactStorage::connect(&self.origin, "us-east-1", "key", "secret", None, bucket).unwrap()
    }

    pub(crate) fn put(&self, bucket: &str, key: &str, data: Vec<u8>) {
        self.objects
            .lock()
            .unwrap()
            .insert(format!("{bucket}/{key}"), data);
    }

    pub(crate) fn exists(&self, bucket: &str, key: &str) -> bool {
        self.objects
            .lock()
            .unwrap()
            .contains_key(&format!("{bucket}/{key}"))
    }
}

async fn handle_s3(
    State(objects): State<ObjectStoreMap>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().trim_start_matches('/').to_owned();
    match method {
        Method::HEAD | Method::GET => serve_get(&objects, &path, method == Method::HEAD),
        Method::PUT => serve_put(&objects, path, &headers, body),
        Method::DELETE => {
            objects.lock().unwrap().remove(&path);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn serve_get(objects: &ObjectStoreMap, path: &str, head: bool) -> Response {
    let Some(bytes) = objects.lock().unwrap().get(path).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut resp = if head {
        Response::new(axum::body::Body::empty())
    } else {
        bytes.clone().into_response()
    };
    let hdrs = resp.headers_mut();
    hdrs.insert("etag", "\"v1\"".parse().unwrap());
    hdrs.insert("content-length", bytes.len().to_string().parse().unwrap());
    resp
}

fn serve_put(objects: &ObjectStoreMap, path: String, headers: &HeaderMap, body: Bytes) -> Response {
    if let Some(src) = headers
        .get("x-amz-copy-source")
        .and_then(|v| v.to_str().ok())
    {
        let src_key = src.trim_start_matches('/');
        let Some(bytes) = objects.lock().unwrap().get(src_key).cloned() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        objects.lock().unwrap().insert(path, bytes);
        return (
            StatusCode::OK,
            "<CopyObjectResult><ETag>\"v1\"</ETag></CopyObjectResult>",
        )
            .into_response();
    }
    objects.lock().unwrap().insert(path, body.to_vec());
    (StatusCode::OK, [("etag", "\"v1\"")]).into_response()
}
