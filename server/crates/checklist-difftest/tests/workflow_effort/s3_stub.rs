use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::ObjectServices;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    s3,
    versions::Objects,
};
use checklist_store_core::Identity;
use checklist_store_media_service::media_intake::MediaObjects;
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use ring::digest;
use sqlx::{ConnectOptions, PgPool};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

const MANAGED_BUCKET: &str = "effort-managed";
const EXPORTS_BUCKET: &str = "effort-exports";
const REGION: &str = "us-east-1";
const ACCESS_KEY: &str = "effort-s3-key";
const SECRET_KEY: &str = "effort-s3-secret";
const MAX_OBJECT_BYTES: usize = 16 * 1024 * 1024;

type StoreMap = Arc<Mutex<HashMap<String, Vec<u8>>>>;

pub(super) struct ObjectStack {
    pub(super) services: ObjectServices,
    pub(super) transfer_origin: String,
    s3_task: JoinHandle<()>,
    edge_task: JoinHandle<()>,
}

impl Drop for ObjectStack {
    fn drop(&mut self) {
        self.edge_task.abort();
        self.s3_task.abort();
    }
}

impl ObjectStack {
    pub(super) async fn start(pool: &PgPool, identity: Identity, edge_tls: &RustlsConfig) -> Self {
        let (s3_addr, s3_task) = start_s3_stub().await;
        let buckets = BucketNames::new(MANAGED_BUCKET, EXPORTS_BUCKET).expect("bucket names");
        let (transfer_origin, edge_task) =
            start_edge(pool, identity, s3_addr, buckets.clone(), edge_tls).await;
        let s3_url = format!("http://{s3_addr}");
        let services = build_services(pool, &s3_url, &transfer_origin, buckets);
        Self {
            services,
            transfer_origin,
            s3_task,
            edge_task,
        }
    }
}

async fn start_s3_stub() -> (SocketAddr, JoinHandle<()>) {
    let store: StoreMap = Arc::new(Mutex::new(HashMap::new()));
    let app = Router::new().fallback(handle_s3).with_state(store);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind S3 stub");
    let addr = listener.local_addr().expect("S3 stub addr");
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, task)
}

async fn start_edge(
    pool: &PgPool,
    identity: Identity,
    s3_addr: SocketAddr,
    buckets: BucketNames,
    edge_tls: &RustlsConfig,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind edge");
    let port = listener.local_addr().expect("edge addr").port();
    let origin = format!("https://localhost:{port}");
    let mut tls = edge_tls.get_inner().as_ref().clone();
    tls.alpn_protocols.clear();
    let dsn = pool.connect_options().to_url_lossy();
    let authority =
        Authority::connect(dsn.as_str(), identity.server_id, identity.incarnation, None)
            .await
            .expect("edge authority connect");
    let edge = Arc::new(
        Edge::new(authority, s3_addr, &origin, buckets, tls).expect("create transfer edge"),
    );
    let task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            edge.accept(socket);
        }
    });
    (origin, task)
}

fn build_services(
    pool: &PgPool,
    s3_url: &str,
    transfer_origin: &str,
    buckets: BucketNames,
) -> ObjectServices {
    let maintenance = Arc::new(
        Maintenance::new(
            MaintenanceEndpoint {
                url: s3_url,
                region: REGION,
                key: ACCESS_KEY,
                secret: SECRET_KEY,
                ca: None,
            },
            buckets.clone(),
            pool.clone(),
        )
        .expect("maintenance client"),
    );
    let signer = Signer::new(
        transfer_origin,
        REGION,
        ACCESS_KEY,
        SECRET_KEY,
        buckets.clone(),
    )
    .expect("transfer signer");
    let bucket = s3::connect(s3_url, REGION, buckets.managed(), ACCESS_KEY, SECRET_KEY)
        .expect("media s3 bucket");
    let media = Arc::new(MediaObjects::new(
        maintenance.clone(),
        bucket,
        buckets.clone(),
        Some(signer.clone()),
    ));
    let objects = Arc::new(Objects::new(buckets, (*maintenance).clone(), Some(signer)));
    ObjectServices {
        objects,
        media,
        maintenance,
    }
}

async fn handle_s3(State(store): State<StoreMap>, request: Request) -> Response {
    let method = request.method().clone();
    let path = decode_path(request.uri().path());
    let headers = request.headers().clone();
    match method {
        Method::HEAD => handle_head(&store, &path),
        Method::GET => handle_get(&store, &path, &headers),
        Method::DELETE => {
            store.lock().expect("s3 lock").remove(&path);
            StatusCode::NO_CONTENT.into_response()
        }
        Method::PUT => handle_put(&store, &path, &headers, request.into_body()).await,
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn handle_head(store: &StoreMap, path: &str) -> Response {
    let trimmed = path.trim_matches('/');
    if !trimmed.contains('/') {
        return StatusCode::OK.into_response();
    }
    let guard = store.lock().expect("s3 lock");
    let Some(bytes) = guard.get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut resp = StatusCode::OK.into_response();
    set_object_headers(resp.headers_mut(), bytes);
    resp
}

fn handle_get(store: &StoreMap, path: &str, headers: &HeaderMap) -> Response {
    let guard = store.lock().expect("s3 lock");
    let Some(bytes) = guard.get(path) else {
        return not_found_xml();
    };
    if let Some((start, end)) = parse_range(headers, bytes.len()) {
        let slice = bytes[start..=end].to_vec();
        let cr = format!("bytes {start}-{end}/{}", bytes.len());
        let mut resp = (StatusCode::PARTIAL_CONTENT, slice).into_response();
        resp.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&cr).expect("content-range"),
        );
        resp.headers_mut().insert(header::ETAG, etag_header(bytes));
        return resp;
    }
    let mut resp = (StatusCode::OK, bytes.clone()).into_response();
    set_object_headers(resp.headers_mut(), bytes);
    resp
}

async fn handle_put(store: &StoreMap, path: &str, headers: &HeaderMap, body: Body) -> Response {
    if let Some(src_raw) = headers
        .get("x-amz-copy-source")
        .and_then(|v| v.to_str().ok())
    {
        return handle_copy(store, path, src_raw, headers);
    }
    let bytes = to_bytes(body, MAX_OBJECT_BYTES)
        .await
        .expect("read S3 PUT body")
        .to_vec();
    let mut guard = store.lock().expect("s3 lock");
    let create_only = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        == Some("*");
    if create_only && guard.contains_key(path) {
        return StatusCode::PRECONDITION_FAILED.into_response();
    }
    let tag = etag_value(&bytes);
    let sha: [u8; 32] = digest::digest(&digest::SHA256, &bytes)
        .as_ref()
        .try_into()
        .expect("sha256 bytes");
    let checksum_b64 = checklist_object_operations::backend::checksum(&sha);
    guard.insert(path.to_owned(), bytes);
    let mut resp = StatusCode::OK.into_response();
    resp.headers_mut()
        .insert(header::ETAG, HeaderValue::from_str(&tag).expect("etag"));
    resp.headers_mut().insert(
        "x-amz-checksum-sha256",
        HeaderValue::from_str(&checksum_b64).expect("checksum header"),
    );
    resp.headers_mut().insert(
        "x-amz-checksum-type",
        HeaderValue::from_static("FULL_OBJECT"),
    );
    resp
}

fn handle_copy(store: &StoreMap, dest: &str, src_raw: &str, headers: &HeaderMap) -> Response {
    let src = format!("/{}", decode_path(src_raw).trim_start_matches('/'));
    let mut guard = store.lock().expect("s3 lock");
    let Some(bytes) = guard.get(&src).cloned() else {
        return not_found_xml();
    };
    let tag = etag_value(&bytes);
    if let Some(expected) = headers
        .get("x-amz-copy-source-if-match")
        .and_then(|v| v.to_str().ok())
        && expected.trim_matches('"') != tag.trim_matches('"')
    {
        return StatusCode::PRECONDITION_FAILED.into_response();
    }
    guard.insert(dest.to_owned(), bytes);
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <CopyObjectResult><ETag>{tag}</ETag></CopyObjectResult>"
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/xml")],
        xml,
    )
        .into_response()
}

fn set_object_headers(headers: &mut HeaderMap, bytes: &[u8]) {
    headers.insert(header::ETAG, etag_header(bytes));
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&bytes.len().to_string()).expect("content-length"),
    );
}

fn etag_value(bytes: &[u8]) -> String {
    let digest = digest::digest(&digest::SHA256, bytes);
    let mut hex = String::with_capacity(34);
    hex.push('"');
    for byte in &digest.as_ref()[..16] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex.push('"');
    hex
}

fn etag_header(bytes: &[u8]) -> HeaderValue {
    HeaderValue::from_str(&etag_value(bytes)).expect("etag header")
}

fn not_found_xml() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "application/xml")],
        "<Error><Code>NoSuchKey</Code><Message>Not found</Message></Error>",
    )
        .into_response()
}

fn parse_range(headers: &HeaderMap, len: usize) -> Option<(usize, usize)> {
    let range = headers.get(header::RANGE)?.to_str().ok()?;
    let (start, end) = range.strip_prefix("bytes=")?.split_once('-')?;
    let start: usize = start.parse().ok()?;
    let end: usize = end.parse().ok()?;
    (start <= end && end < len).then_some((start, end))
}

fn decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let Some(val) = decode_hex_pair(bytes[idx + 1], bytes[idx + 2])
        {
            out.push(val);
            idx += 3;
            continue;
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

fn decode_hex_pair(hi: u8, lo: u8) -> Option<u8> {
    let hex = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    Some((hex(hi)? << 4) | hex(lo)?)
}
