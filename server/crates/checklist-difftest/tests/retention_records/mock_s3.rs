//! Minimal in-process HTTP S3 stub with an optional CopyObject pause hook
//! for cleanup-worker recheck race tests and measurements.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use checklist_object_operations::backups::ExactStorage;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

pub(crate) const MANAGED_BUCKET: &str = "managed";
pub(crate) const RECOVERY_BUCKET: &str = "recovery";

pub(crate) struct CopyHook {
    pub(crate) entered: oneshot::Sender<()>,
    pub(crate) release: oneshot::Receiver<()>,
}

struct MockState {
    objects: Mutex<HashMap<String, Vec<u8>>>,
    copy_hook: tokio::sync::Mutex<Option<CopyHook>>,
}

pub(crate) struct MockS3 {
    origin: String,
    state: Arc<MockState>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockS3 {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockS3 {
    pub(crate) async fn start(copy_hook: Option<CopyHook>) -> Self {
        let state = Arc::new(MockState {
            objects: Mutex::new(HashMap::new()),
            copy_hook: tokio::sync::Mutex::new(copy_hook),
        });
        let app = axum::Router::new()
            .fallback(handle_s3)
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            origin: format!("http://{addr}"),
            state,
            handle,
        }
    }

    pub(crate) fn storage(&self, bucket: &str) -> ExactStorage {
        ExactStorage::connect(&self.origin, "us-east-1", "key", "secret", None, bucket).unwrap()
    }

    pub(crate) fn put(&self, bucket: &str, key: &str, data: Vec<u8>) {
        let path = format!("{bucket}/{key}");
        self.state.objects.lock().unwrap().insert(path, data);
    }
}

async fn handle_s3(
    State(state): State<Arc<MockState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().trim_start_matches('/').to_owned();
    if method == Method::HEAD || method == Method::GET {
        let found = state.objects.lock().unwrap().get(&path).cloned();
        let Some(bytes) = found else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let mut resp = if method == Method::HEAD {
            Response::new(axum::body::Body::empty())
        } else {
            bytes.clone().into_response()
        };
        let hdrs = resp.headers_mut();
        hdrs.insert("etag", "\"v1\"".parse().unwrap());
        hdrs.insert("content-length", bytes.len().to_string().parse().unwrap());
        return resp;
    }
    if method == Method::PUT {
        return handle_put(&state, path, &headers, body).await;
    }
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

async fn handle_put(state: &MockState, path: String, headers: &HeaderMap, body: Bytes) -> Response {
    if let Some(source) = headers
        .get("x-amz-copy-source")
        .and_then(|v| v.to_str().ok())
    {
        if let Some(hook) = state.copy_hook.lock().await.take() {
            let _ = hook.entered.send(());
            let _ = hook.release.await;
        }
        let src_key = source.trim_start_matches('/').to_owned();
        let copied = state.objects.lock().unwrap().get(&src_key).cloned();
        let Some(bytes) = copied else {
            return StatusCode::NOT_FOUND.into_response();
        };
        state.objects.lock().unwrap().insert(path, bytes);
        return (
            StatusCode::OK,
            "<CopyObjectResult><ETag>\"v1\"</ETag></CopyObjectResult>",
        )
            .into_response();
    }
    state.objects.lock().unwrap().insert(path, body.to_vec());
    (StatusCode::OK, [("etag", "\"v1\"")]).into_response()
}
