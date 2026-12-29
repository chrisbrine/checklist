use crate::{Error, FRAME_BYTES, REQUEST_TIME, health::Trust};
use reqwest::{
    Certificate, Client, Method, RequestBuilder, Response, StatusCode, Url, header,
    redirect::Policy,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::time::Duration;

mod read_only;
use read_only::is_read_only_mcp_post;

const INITIAL_JSON_RESERVE: usize = 4 * 1024 * 1024;
const POOL_IDLE: Duration = Duration::from_millis(1500);
const REPEATABLE_MINTS: [&str; 3] = [
    "/v1/command-admissions",
    "/v1/auth/token/challenge",
    "/v1/auth/agents/challenge",
];
#[derive(Clone)]
pub struct Clients {
    pub pooled: Client,
    pub object: Client,
    pub single_use: Client,
}
impl Clients {
    pub fn new(trust: &Trust<'_>, https_only: bool) -> Result<Self, Error> {
        let roots = parse_roots(trust).map_err(Error::Invalid)?;
        let r = roots.as_deref();
        Ok(Self {
            pooled: build_client(r, https_only, Some(REQUEST_TIME), false)?,
            object: build_client(r, https_only, None, false)?,
            single_use: build_client(r, https_only, Some(REQUEST_TIME), true)?,
        })
    }
}

#[cfg(test)]
pub(crate) fn server_client(
    trust: &Trust<'_>,
    https_only: bool,
    read_timeout: Option<Duration>,
) -> Result<Client, Error> {
    let roots = parse_roots(trust).map_err(Error::Invalid)?;
    build_client(roots.as_deref(), https_only, read_timeout, false)
}

#[cfg(test)]
fn single_use_client(trust: &Trust<'_>, https_only: bool) -> Result<Client, Error> {
    Ok(Clients::new(trust, https_only)?.single_use)
}

pub(crate) fn parse_roots(trust: &Trust<'_>) -> Result<Option<Vec<Certificate>>, &'static str> {
    let Trust::PemRoots(pem) = trust else {
        return Ok(None);
    };
    let bad = "invalid endpoint CA roots";
    if pem.len() > 1024 * 1024 {
        return Err(bad);
    }
    let roots = Certificate::from_pem_bundle(pem).map_err(|_| bad)?;
    (!roots.is_empty()).then_some(Some(roots)).ok_or(bad)
}

pub(crate) fn hardened_client_builder(
    https_only: bool,
    roots: Option<&[Certificate]>,
) -> reqwest::ClientBuilder {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let b = Client::builder()
        .https_only(https_only)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(5));
    match roots {
        Some(r) => b.tls_certs_only(r.to_vec()),
        None => b,
    }
}

fn build_client(
    roots: Option<&[Certificate]>,
    https_only: bool,
    read_timeout: Option<Duration>,
    single_use: bool,
) -> Result<Client, Error> {
    let mut b = hardened_client_builder(https_only, roots).pool_idle_timeout(Some(POOL_IDLE));
    if let Some(t) = read_timeout {
        b = b.read_timeout(t);
    }
    if single_use {
        b = b.pool_max_idle_per_host(0);
    }
    b.build()
        .map_err(|_| Error::Invalid("could not configure endpoint TLS"))
}
pub fn with_json<T: Serialize + ?Sized>(
    request: RequestBuilder,
    value: &T,
) -> Result<RequestBuilder, Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Invalid("invalid JSON request"))?;
    if bytes.len() > FRAME_BYTES {
        return Err(Error::Invalid("JSON request exceeds the frame limit"));
    }
    Ok(request
        .header(header::CONTENT_TYPE, "application/json")
        .body(bytes))
}

pub async fn send(request: RequestBuilder) -> Result<Response, Error> {
    let (client, request) = request.build_split();
    let request = request.map_err(|_| Error::Invalid("invalid HTTPS request"))?;
    if request.url().as_str().len() > 16 * 1024 {
        return Err(Error::Invalid("request URL exceeds the limit"));
    }
    let retry = is_retryable_request(&request)
        .then(|| request.try_clone())
        .flatten();
    match client.execute(request).await {
        Ok(response) => Ok(response),
        Err(error) => match retry.filter(|_| can_retry_transport(&error)) {
            Some(next) => client.execute(next).await.map_err(|_| Error::Network),
            None => Err(Error::Network),
        },
    }
}

fn is_retryable_request(request: &reqwest::Request) -> bool {
    matches!(*request.method(), Method::GET | Method::HEAD)
        || is_read_only_mcp_post(request)
        || (*request.method() == Method::POST && REPEATABLE_MINTS.contains(&request.url().path()))
}

fn can_retry_transport(error: &reqwest::Error) -> bool {
    !error.is_timeout() && (error.is_connect() || error.is_request() || error.is_body())
}

pub fn media_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case(expected))
}

pub(crate) fn check_encoding(response: &Response) -> Result<(), Error> {
    if response
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|v| v != "identity")
    {
        return Err(Error::Protocol("compressed Checklist response refused"));
    }
    Ok(())
}

fn bounded_json_capacity(content_length: Option<u64>) -> Result<usize, Error> {
    let Some(len) = content_length else {
        return Ok(0);
    };
    if len > FRAME_BYTES as u64 {
        return Err(Error::Protocol("response exceeds the frame limit"));
    }
    Ok((len as usize).min(INITIAL_JSON_RESERVE))
}
fn parse_json_bytes(bytes: &[u8]) -> Result<Value, Error> {
    let bad = || Error::Protocol("invalid JSON response");
    serde_json::from_str(std::str::from_utf8(bytes).map_err(|_| bad())?).map_err(|_| bad())
}
async fn collect_rest(
    mut response: Response,
    first: &[u8],
    second: &[u8],
    initial: usize,
) -> Result<Vec<u8>, Error> {
    let over = Error::Protocol("response exceeds the frame limit");
    let combined = first
        .len()
        .checked_add(second.len())
        .filter(|&n| n <= FRAME_BYTES)
        .ok_or(over.clone())?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(initial.max(combined))
        .map_err(|_| Error::Network)?;
    bytes.extend_from_slice(first);
    bytes.extend_from_slice(second);
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Network)? {
        if chunk.len() > FRAME_BYTES - bytes.len() {
            return Err(over);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub async fn read_json(mut response: Response) -> Result<Value, Error> {
    check_encoding(&response)?;
    if !media_type(&response, "application/json") {
        return Err(Error::Protocol("expected a JSON response"));
    }
    let initial = bounded_json_capacity(response.content_length())?;
    let Some(first) = response.chunk().await.map_err(|_| Error::Network)? else {
        return Err(Error::Protocol("invalid JSON response"));
    };
    if first.len() > FRAME_BYTES {
        return Err(Error::Protocol("response exceeds the frame limit"));
    }
    match response.chunk().await.map_err(|_| Error::Network)? {
        None => parse_json_bytes(&first),
        Some(second) => parse_json_bytes(&collect_rest(response, &first, &second, initial).await?),
    }
}

pub async fn read_command_reply(request: RequestBuilder) -> Result<Value, Error> {
    let response = send(request.timeout(REQUEST_TIME)).await?;
    let s = response.status();
    if s.is_server_error() || matches!(s, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(Error::Http(s));
    }
    reply_value(response).await
}
pub async fn read_reply(request: RequestBuilder) -> Result<Value, Error> {
    reply_value(send(request.timeout(REQUEST_TIME)).await?).await
}
pub async fn read_issuer_reply(request: RequestBuilder) -> Result<Value, Error> {
    let response = send(request.timeout(REQUEST_TIME)).await?;
    if response.status() == StatusCode::UNAUTHORIZED {
        return Err(Error::Http(StatusCode::UNAUTHORIZED));
    }
    reply_value(response).await
}
async fn reply_value(response: Response) -> Result<Value, Error> {
    let status = response.status();
    if status.is_success() {
        return read_json(response).await;
    }
    if status.is_redirection() || !media_type(&response, "application/json") {
        return Err(Error::Http(status));
    }
    let value = read_json(response).await?;
    value
        .get("error")
        .is_some()
        .then_some(value)
        .ok_or(Error::Http(status))
}
pub async fn read_success<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Error> {
    let response = send(request.timeout(REQUEST_TIME)).await?;
    if !response.status().is_success() {
        return Err(Error::Http(response.status()));
    }
    let mut value = read_json(response).await?;
    let data = value.get_mut("data").map(Value::take).unwrap_or(value);
    serde_json::from_value(data).map_err(|_| Error::Protocol("invalid Checklist success envelope"))
}
pub fn origin_request(
    client: &Client,
    origin: &Url,
    method: Method,
    segments: &[&str],
    query: &[(String, String)],
) -> RequestBuilder {
    let mut url = origin.clone();
    url.path_segments_mut()
        .expect("validated HTTPS origin")
        .pop_if_empty()
        .extend(segments);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    client
        .request(method, url)
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::CACHE_CONTROL, "no-store")
}

#[cfg(test)]
mod stale_tests;
#[cfg(test)]
mod tests;
