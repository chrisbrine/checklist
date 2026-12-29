//! Bounded requests for the exclusively fenced move namespace.

use futures_util::TryStreamExt;
use object_store::{
    ClientOptions, ObjectStoreExt, RetryConfig,
    aws::{AmazonS3, AmazonS3Builder},
    client::{
        HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpService,
    },
    path::Path,
};
use ring::digest::{Context, SHA256};
use std::{cell::Cell, future::Future, io, pin::Pin, time::Duration};

use super::FileProof;

pub const MAX_RETRIES: u8 = 3;

tokio::task_local! {
    static STATUS: Cell<Option<u16>>;
}

#[derive(Debug)]
struct MoveHttpConnector(reqwest::Client);

impl HttpConnector for MoveHttpConnector {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(Transport(HttpClient::new(self.0.clone()))))
    }
}

#[derive(Debug)]
struct Transport(HttpClient);

impl HttpService for Transport {
    fn call<'a, 'async_trait>(
        &'a self,
        request: HttpRequest,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<HttpResponse, HttpError>> + Send + 'async_trait,
        >,
    >
    where
        'a: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let full_read = request.method().as_str() == "GET";
            observe_response(full_read, self.0.execute(request).await?)
        })
    }
}

fn observe_response(full_read: bool, response: HttpResponse) -> Result<HttpResponse, HttpError> {
    let status = response.status();
    let _ = STATUS.try_with(|state| state.set(Some(status.as_u16())));
    if full_read
        && status.is_success()
        && (status.as_u16() != 200 || response.headers().contains_key("content-range"))
    {
        return Err(HttpError::new(
            HttpErrorKind::Decode,
            io::Error::other("partial object readback"),
        ));
    }
    Ok(response)
}

#[derive(Debug, PartialEq, Eq)]
pub struct MoveRequestError {
    pub reason: &'static str,
    pub status: Option<u16>,
    pub retries: u8,
}

pub async fn request<T>(
    retry_same_request: bool,
    mut observe_retry: impl FnMut(&MoveRequestError),
    mut attempt: impl AsyncFnMut() -> object_store::Result<T>,
) -> Result<T, MoveRequestError> {
    let mut retries = 0;
    loop {
        let (result, status) = STATUS
            .scope(Cell::new(None), async {
                let result = attempt().await;
                (result, STATUS.with(Cell::get))
            })
            .await;
        let error = match result {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let (reason, transient) = classify(status, &error);
        let failure = MoveRequestError {
            reason,
            status,
            retries,
        };
        if !retry_same_request || !transient || retries == MAX_RETRIES {
            return Err(failure);
        }
        observe_retry(&failure);
        retries += 1;
        tokio::time::sleep(Duration::from_millis(200 << (retries - 1))).await;
    }
}

fn classify(status: Option<u16>, error: &object_store::Error) -> (&'static str, bool) {
    match status {
        Some(401) => ("unauthenticated", false),
        Some(403) => ("refused", false),
        Some(404) => ("not found", false),
        Some(408 | 429 | 500 | 502 | 503 | 504) => ("HTTP response", true),
        Some(300..=599) => ("HTTP response", false),
        _ => classify_transport(error),
    }
}

fn classify_transport(error: &object_store::Error) -> (&'static str, bool) {
    let mut source: &dyn std::error::Error = error;
    while let Some(inner) = source.source() {
        if inner.is::<ByteMismatch>() {
            return ("length or digest unproved", false);
        }
        if let Some(http) = inner.downcast_ref::<HttpError>() {
            return match http.kind() {
                HttpErrorKind::Connect => ("connection", true),
                HttpErrorKind::Timeout => ("timeout", true),
                HttpErrorKind::Interrupted | HttpErrorKind::Request => ("interrupted", true),
                HttpErrorKind::Decode => ("invalid response", false),
                _ => ("transport", false),
            };
        }
        source = inner;
    }
    ("invalid response", false)
}

/// Build an S3 client for an already validated move namespace. The wrapper
/// owns retries so creating or completing a multipart upload stays single-shot.
pub fn connect(
    endpoint: &str,
    region: &str,
    access: &str,
    secret: &str,
    ca: Option<&[u8]>,
    bucket: &str,
) -> object_store::Result<AmazonS3> {
    let http = endpoint.starts_with("http:");
    let client = move_client(http, ca).map_err(|source| object_store::Error::Generic {
        store: "move HTTP client",
        source: Box::new(source),
    })?;
    AmazonS3Builder::new()
        .with_endpoint(endpoint)
        .with_region(region)
        .with_bucket_name(bucket)
        .with_access_key_id(access)
        .with_secret_access_key(secret)
        .with_client_options(ClientOptions::new().with_allow_http(http))
        .with_http_connector(MoveHttpConnector(client))
        .with_retry(RetryConfig {
            max_retries: 0,
            ..Default::default()
        })
        .build()
}

fn move_client(http: bool, ca: Option<&[u8]>) -> reqwest::Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut builder = reqwest::Client::builder()
        .https_only(!http)
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(60));
    if let Some(ca) = ca {
        builder = builder.tls_certs_merge(reqwest::Certificate::from_pem_bundle(ca)?);
    }
    builder.build()
}

/// Read a whole object and bound hashing to the expected length.
pub async fn verify(client: &AmazonS3, path: &Path, proof: FileProof) -> object_store::Result<()> {
    let result = client.get(path).await?;
    if result.meta.e_tag.is_none()
        || result.meta.size != proof.bytes
        || result.range != (0..proof.bytes)
    {
        return Err(byte_mismatch());
    }
    let mut remaining = proof.bytes;
    let mut hash = Context::new(&SHA256);
    let mut body = result.into_stream();
    while let Some(bytes) = body.try_next().await? {
        let Some(unread) = remaining.checked_sub(bytes.len() as u64) else {
            return Err(byte_mismatch());
        };
        remaining = unread;
        hash.update(&bytes);
    }
    if remaining == 0 && hash.finish().as_ref() == proof.sha256 {
        Ok(())
    } else {
        Err(byte_mismatch())
    }
}

#[derive(Debug)]
struct ByteMismatch;

impl std::fmt::Display for ByteMismatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("length or digest unproved")
    }
}

impl std::error::Error for ByteMismatch {}

fn byte_mismatch() -> object_store::Error {
    object_store::Error::Generic {
        store: "move readback",
        source: Box::new(ByteMismatch),
    }
}
