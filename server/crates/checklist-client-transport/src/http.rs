use crate::health::Trust;
use crate::{Error, FRAME_BYTES, REQUEST_TIME};
use reqwest::{
    Certificate, Client, Method, RequestBuilder, Response, StatusCode, Url, header,
    redirect::Policy,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;

/// Build an origin client or an upload client with the same transport policy.
pub fn server_client(
    trust: &Trust<'_>,
    https_only: bool,
    read_timeout: Option<Duration>,
) -> Result<Client, Error> {
    let builder = Client::builder()
        .https_only(https_only)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .pool_idle_timeout(Some(Duration::from_secs(8)))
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
    builder
        .build()
        .map_err(|_| Error::Invalid("could not configure endpoint TLS"))
}

pub fn with_json(request: RequestBuilder, value: &Value) -> Result<RequestBuilder, Error> {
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
    let retry = request.try_clone();
    match client.execute(request).await {
        Ok(response) => Ok(response),
        Err(error) => match retry.filter(|next| can_retry_transport(&error, next)) {
            Some(next) => client.execute(next).await.map_err(|_| Error::Network),
            None => Err(Error::Network),
        },
    }
}

fn can_retry_transport(error: &reqwest::Error, request: &reqwest::Request) -> bool {
    if error.is_timeout() {
        return false;
    }
    if error.is_connect() {
        return true;
    }
    if !error.is_request() && !error.is_body() {
        return false;
    }
    matches!(*request.method(), Method::GET | Method::HEAD) || is_read_only_mcp_post(request)
}

fn is_read_only_mcp_post(request: &reqwest::Request) -> bool {
    if *request.method() != Method::POST || request.url().path() != "/mcp" {
        return false;
    }
    let Some(bytes) = request.body().and_then(reqwest::Body::as_bytes) else {
        return false;
    };
    let Ok(body) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let Some(method) = body["method"].as_str() else {
        return false;
    };
    if matches!(
        method,
        "ping" | "tools/list" | "resources/list" | "resources/read"
    ) {
        return true;
    }
    if method != "tools/call" {
        return false;
    }
    matches!(
        body["params"]["name"].as_str(),
        Some(
            "service_info"
                | "project_list"
                | "project_resolve"
                | "task_list"
                | "task_get"
                | "task_context"
                | "triage_list"
                | "epic_list"
                | "relation_list"
                | "taxonomy_get"
                | "policy_get"
                | "project_settings_get"
                | "attachment_list"
                | "review_context"
                | "session_inbox"
                | "command_status"
                | "operation_get"
                | "operation_wait"
        )
    )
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

pub async fn read_json(mut response: Response) -> Result<Value, Error> {
    check_encoding(&response)?;
    if !media_type(&response, "application/json") {
        return Err(Error::Protocol("expected a JSON response"));
    }
    if response
        .content_length()
        .is_some_and(|len| len > FRAME_BYTES as u64)
    {
        return Err(Error::Protocol("response exceeds the frame limit"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Network)? {
        if chunk.len() > FRAME_BYTES - bytes.len() {
            return Err(Error::Protocol("response exceeds the frame limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Protocol("invalid JSON response"))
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
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn read_only_mcp_post_matches_only_safe_mcp_reads() {
        let client = server_client(&Trust::Platform, false, None).unwrap();
        let make = |path: &str, body: Value| {
            let req = client
                .post(format!("http://127.0.0.1:1{path}"))
                .body(body.to_string())
                .build()
                .unwrap();
            is_read_only_mcp_post(&req)
        };
        assert!(make("/mcp", json!({"method":"tools/list"})));
        assert!(make(
            "/mcp",
            json!({"method":"tools/call","params":{"name":"task_list"}})
        ));
        assert!(!make(
            "/mcp",
            json!({"method":"tools/call","params":{"name":"task_create"}})
        ));
        assert!(!make(
            "/v1/commands/task_list",
            json!({"method":"tools/call","params":{"name":"task_list"}})
        ));
    }

    #[tokio::test]
    async fn send_retries_read_only_mcp_post_after_stale_keepalive_close() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 1024];
            let _ = first.read(&mut buf).await.unwrap();
            let ok = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
            first.write_all(ok).await.unwrap();
            drop(first);
            let (mut second, _) = listener.accept().await.unwrap();
            let _ = second.read(&mut buf).await.unwrap();
            second.write_all(ok).await.unwrap();
        });
        let client = server_client(&Trust::Platform, false, Some(Duration::from_secs(5))).unwrap();
        let url = format!("http://{addr}/mcp");
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"task_list"}});
        let r1 = with_json(client.post(&url), &body).unwrap();
        assert_eq!(read_json(send(r1).await.unwrap()).await.unwrap(), json!({"ok":true}));
        tokio::time::sleep(Duration::from_millis(25)).await;
        let r2 = with_json(client.post(&url), &body).unwrap();
        assert_eq!(read_json(send(r2).await.unwrap()).await.unwrap(), json!({"ok":true}));
        server.await.unwrap();
    }
}
