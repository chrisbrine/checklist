use crate::health::Trust;
use crate::{Error, FRAME_BYTES, REQUEST_TIME};
use reqwest::{
    Certificate, Client, Method, RequestBuilder, Response, StatusCode, Url, header,
    redirect::Policy,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::time::Duration;

const INITIAL_JSON_RESERVE: usize = 4 * 1024 * 1024;

/// The server closes an idle keep-alive connection 3 s after its last response
/// (its HTTP/1 header read timeout). Reuse a pooled connection only well inside
/// that window, so a request never races the server's close (CL-708).
const POOL_IDLE: Duration = Duration::from_millis(1500);

/// The clients of one server origin, all with the same transport policy.
#[derive(Clone)]
pub struct Clients {
    /// Bounded requests on pooled connections.
    pub pooled: Client,
    /// Object transfers, with no read timeout.
    pub object: Client,
    /// A new connection for every request. Use it for a request that must never
    /// be sent twice, such as a token refresh: it cannot meet a pooled
    /// connection that the server has already closed (CL-708).
    pub single_use: Client,
}

impl Clients {
    pub fn new(trust: &Trust<'_>, https_only: bool) -> Result<Self, Error> {
        Ok(Self {
            pooled: server_client(trust, https_only, Some(REQUEST_TIME))?,
            object: server_client(trust, https_only, None)?,
            single_use: single_use_client(trust, https_only)?,
        })
    }
}

/// Build an origin client or an upload client with the same transport policy.
pub(crate) fn server_client(
    trust: &Trust<'_>,
    https_only: bool,
    read_timeout: Option<Duration>,
) -> Result<Client, Error> {
    client_builder(trust, https_only, read_timeout)?
        .build()
        .map_err(|_| Error::Invalid("could not configure endpoint TLS"))
}

fn single_use_client(trust: &Trust<'_>, https_only: bool) -> Result<Client, Error> {
    client_builder(trust, https_only, Some(REQUEST_TIME))?
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|_| Error::Invalid("could not configure endpoint TLS"))
}

fn client_builder(
    trust: &Trust<'_>,
    https_only: bool,
    read_timeout: Option<Duration>,
) -> Result<reqwest::ClientBuilder, Error> {
    let builder = Client::builder()
        .https_only(https_only)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .pool_idle_timeout(Some(POOL_IDLE))
        .connect_timeout(Duration::from_secs(5));
    let mut builder = match read_timeout {
        Some(timeout) => builder.read_timeout(timeout),
        None => builder,
    };
    if let Trust::PemRoots(pem) = trust {
        let invalid = Error::Invalid("invalid endpoint CA roots");
        if pem.len() > 1024 * 1024 {
            return Err(invalid);
        }
        let roots = Certificate::from_pem_bundle(pem).map_err(|_| invalid.clone())?;
        if roots.is_empty() {
            return Err(invalid);
        }
        builder = builder.tls_certs_only(roots);
    }
    Ok(builder)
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
    // Only reads (CL-672) and repeatable mints (CL-708) are cloned for the one
    // transport retry, for example after the server closed a pooled connection
    // as the request arrived. A write is not retried here: it returns
    // Error::Network, and the caller replays it with its own admission.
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
        || is_repeatable_mint(request)
}

/// POSTs that only mint a fresh command admission or challenge. A repeat leaves
/// one more unused value that expires, and changes nothing else. The token
/// refresh and enrollment finishes are not here: a repeated refresh fences the
/// whole token family, so those use `single_use_client` instead.
const REPEATABLE_MINTS: [&str; 3] = [
    "/v1/command-admissions",
    "/v1/auth/token/challenge",
    "/v1/auth/agents/challenge",
];

fn is_repeatable_mint(request: &reqwest::Request) -> bool {
    *request.method() == Method::POST && REPEATABLE_MINTS.contains(&request.url().path())
}

fn can_retry_transport(error: &reqwest::Error) -> bool {
    !error.is_timeout() && (error.is_connect() || error.is_request() || error.is_body())
}

#[derive(Deserialize)]
struct McpPostProbe<'a> {
    method: Option<&'a str>,
    params: Option<McpParamsProbe<'a>>,
}

#[derive(Deserialize)]
struct McpParamsProbe<'a> {
    name: Option<&'a str>,
}

fn header_str<'a>(request: &'a reqwest::Request, name: &str) -> Option<&'a str> {
    let mut values = request.headers().get_all(name).iter();
    let first = values.next()?.to_str().ok();
    values.next().is_none().then_some(first).flatten()
}

fn is_read_only_mcp_post(request: &reqwest::Request) -> bool {
    if *request.method() != Method::POST || request.url().path() != "/mcp" {
        return false;
    }
    if let Some(method) = header_str(request, "mcp-method") {
        return is_read_only_mcp_method(method, header_str(request, "mcp-name"));
    }
    let Some(bytes) = request.body().and_then(reqwest::Body::as_bytes) else {
        return false;
    };
    let Ok(body) = serde_json::from_slice::<McpPostProbe<'_>>(bytes) else {
        return false;
    };
    body.method
        .is_some_and(|m| is_read_only_mcp_method(m, body.params.and_then(|p| p.name)))
}

const READ_ONLY_MCP_TOOLS: &str = "service_info project_list project_resolve task_list task_get \
    task_context triage_list epic_list relation_list taxonomy_get policy_get project_settings_get \
    attachment_list review_context session_inbox command_status operation_get operation_wait";

fn is_read_only_mcp_method(method: &str, tool: Option<&str>) -> bool {
    matches!(
        method,
        "ping" | "tools/list" | "resources/list" | "resources/read"
    ) || (method == "tools/call"
        && tool.is_some_and(|t| READ_ONLY_MCP_TOOLS.split_ascii_whitespace().any(|n| n == t)))
}

pub fn media_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

pub(crate) fn check_encoding(response: &Response) -> Result<(), Error> {
    if response
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| value != "identity")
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
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Protocol("invalid JSON response"))?;
    serde_json::from_str(text).map_err(|_| Error::Protocol("invalid JSON response"))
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
    let status = response.status();
    if status.is_server_error()
        || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    {
        return Err(Error::Http(status));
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
    // Preserve typed outcomes for callers, including refusal receipts.
    let value = read_json(response).await?;
    if value.get("error").is_none() {
        return Err(Error::Http(status));
    }
    Ok(value)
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

/// Build a bounded protocol request at the configured origin.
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
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_client() -> Client {
        server_client(&Trust::Platform, false, Some(Duration::from_secs(5))).unwrap()
    }

    #[test]
    fn read_only_mcp_post_and_capacity_bounds() {
        let c = test_client();
        let post = |p, b: &'static str| {
            c.post(format!("http://127.0.0.1:1{p}"))
                .body(b)
                .build()
                .unwrap()
        };
        let tools = r#"{"method":"tools/list"}"#;
        let list = r#"{"method":"tools/call","params":{"name":"task_list"}}"#;
        let create = r#"{"method":"tools/call","params":{"name":"task_create"}}"#;
        assert!(is_read_only_mcp_post(&post("/mcp", tools)));
        assert!(is_read_only_mcp_post(&post("/mcp", list)));
        assert!(!is_read_only_mcp_post(&post("/mcp", create)));
        assert!(!is_read_only_mcp_post(&post(
            "/v1/commands/task_list",
            list
        )));
        let hdr = |n, b: &'static str| {
            c.post("http://127.0.0.1:1/mcp")
                .header("mcp-method", "tools/call")
                .header("mcp-name", n)
                .body(b)
                .build()
                .unwrap()
        };
        assert!(is_retryable_request(&hdr("task_context", "{not-parsed")));
        assert!(!is_retryable_request(&hdr("task_create", "{}")));
        let get = c.get("http://127.0.0.1:1/v1/projects").build().unwrap();
        assert!(is_retryable_request(&get) && !is_retryable_request(&post("/v1/commands/x", "")));
        assert_eq!(bounded_json_capacity(None).unwrap(), 0);
        assert_eq!(bounded_json_capacity(Some(4096)).unwrap(), 4096);
        assert_eq!(
            bounded_json_capacity(Some(FRAME_BYTES as u64)).unwrap(),
            INITIAL_JSON_RESERVE
        );
        assert!(bounded_json_capacity(Some(FRAME_BYTES as u64 + 1)).is_err());
    }

    #[tokio::test]
    async fn read_json_handles_chunked_and_presized_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/test", listener.local_addr().unwrap());
        let server = tokio::spawn(serve_two_chunks(listener));
        let resp = send(test_client().get(url)).await.unwrap();
        assert_eq!(
            read_json(resp).await.unwrap(),
            json!({"part": "two-chunks"})
        );
        server.await.unwrap();
    }

    async fn serve_two_chunks(listener: TcpListener) {
        let (mut s, _) = listener.accept().await.unwrap();
        let _ = s.read(&mut [0_u8; 1024]).await.unwrap();
        let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 21\r\n\r\n{\"part\":";
        s.write_all(head).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        s.write_all(b"\"two-chunks\"}").await.unwrap();
    }

    async fn assert_post_ok(client: &Client, url: &str, body: &Value) {
        let req = with_json(client.post(url), body).unwrap();
        let val = read_json(send(req).await.unwrap()).await.unwrap();
        assert_eq!(val, json!({"ok": true}));
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    #[tokio::test]
    async fn send_retries_read_only_mcp_post_and_skips_write_retry_after_stale_keepalive() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = tokio::spawn(reply_and_close_twice(listener));
        let client = test_client();
        let read =
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"task_list"}});
        assert_post_ok(&client, &url, &read).await;
        assert_post_ok(&client, &url, &read).await;
        let write =
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"task_create"}});
        let w = client
            .post(&url)
            .header("mcp-method", "tools/call")
            .header("mcp-name", "task_create");
        assert_eq!(
            send(with_json(w, &write).unwrap()).await.unwrap_err(),
            Error::Network
        );
        server.await.unwrap();
    }

    async fn reply_and_close_twice(listener: TcpListener) {
        for _ in 0..2 {
            let (mut s, _) = listener.accept().await.unwrap();
            let _ = s.read(&mut [0_u8; 1024]).await.unwrap();
            let ok = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
            s.write_all(ok).await.unwrap();
        }
    }
}
