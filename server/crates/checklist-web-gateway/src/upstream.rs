use axum::{
    body::Bytes,
    http::{HeaderMap, Method, header},
};
use reqwest::{Certificate, Client, RequestBuilder, Response, Url};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{fs, net::SocketAddr, path::Path, time::Duration};

use crate::{Failure, Result, config::Config, wire};

pub(crate) const REQUEST_TIME: Duration = Duration::from_secs(15);
pub(crate) const PAGE_BYTES: usize = 4 * 1024 * 1024;

pub(crate) enum AuthFailure {
    Refused,
    Unavailable(Failure),
}

impl From<Failure> for AuthFailure {
    fn from(error: Failure) -> Self {
        Self::Unavailable(error)
    }
}

impl From<AuthFailure> for Failure {
    fn from(error: AuthFailure) -> Self {
        match error {
            AuthFailure::Refused => Self("private authentication was refused"),
            AuthFailure::Unavailable(error) => error,
        }
    }
}

pub(crate) struct Upstream {
    client: Client,
    origin: Url,
    pub(crate) origin_text: String,
    authority: String,
    login: String,
    browser_origin: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AuthResponse<T> {
    Wrapped { data: T },
    Direct(T),
}

impl<T: DeserializeOwned> AuthResponse<T> {
    fn decode(bytes: &[u8]) -> Result<T> {
        match wire::decode(bytes)? {
            Self::Wrapped { data } | Self::Direct(data) => Ok(data),
        }
    }
}

impl Upstream {
    pub(crate) fn new(config: &Config) -> Result<Self> {
        let wire_origin = format!("https://{}", config.api_authority);
        let origin = Url::parse(&wire_origin).map_err(|_| Failure("invalid API authority"))?;
        let (client, origin_text) = configured_client(config, wire_origin)?;
        Ok(Self {
            client,
            origin,
            origin_text,
            authority: config.api_authority.clone(),
            login: config.expected_login.clone(),
            browser_origin: config.expected_browser_origin.clone(),
        })
    }

    pub(crate) fn browser_request(
        &self,
        method: Method,
        path: &str,
        query: &[(String, String)],
        session_id: &str,
    ) -> RequestBuilder {
        let mut url = self.origin.clone();
        url.set_path(path);
        if !query.is_empty() {
            let encoded = checklist_domain::browser_write::encode_query_rfc3986(query);
            url.set_query(Some(&encoded));
        }
        self.client
            .request(method, url)
            .header(header::HOST, &self.authority)
            .header("x-checklist-web-user", &self.login)
            .header("x-checklist-web-origin", &self.browser_origin)
            .header("x-checklist-web-session", session_id)
    }

    pub(crate) async fn auth<T: DeserializeOwned>(
        &self,
        path: &str,
        bearer: Option<&str>,
        body: Option<Value>,
        session_id: &str,
    ) -> Result<T, AuthFailure> {
        let mut request = self
            .browser_request(Method::POST, path, &[], session_id)
            .timeout(REQUEST_TIME);
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let response = request
            .send()
            .await
            .map_err(|_| Failure("private authentication transport failed"))?;
        if matches!(
            response.status(),
            axum::http::StatusCode::UNAUTHORIZED | axum::http::StatusCode::FORBIDDEN
        ) {
            return Err(AuthFailure::Refused);
        }
        if !response.status().is_success() || !content_type(response.headers(), "application/json")
        {
            return Err(Failure("unexpected private authentication response").into());
        }
        let bytes = read_body(response, 16_384).await?;
        Ok(AuthResponse::decode(&bytes)?)
    }
}

fn configured_client(config: &Config, origin: String) -> Result<(Client, String)> {
    #[cfg(feature = "difftest-fixture")]
    if let Some(fixture_origin) = config.fixture_api_origin.as_ref() {
        let client = client_builder(
            &config.api_ca_file,
            &config.api_sni_host,
            config.api_dial_addr,
        )?
        .local_address(config.listen_addr.ip())
        .build()
        .map_err(|_| Failure("cannot initialize fixture HTTPS client"))?;
        return Ok((client, fixture_origin.clone()));
    }
    let client = pinned_client(
        &config.api_ca_file,
        &config.api_sni_host,
        config.api_dial_addr,
    )?;
    Ok((client, origin))
}

/// The server closes an idle keep-alive connection 3 s after its last response
/// (its HTTP/1 header read timeout), and the gateway never retries. Reuse a
/// pooled connection only well inside that window, so a request never races
/// the server's close (CL-708).
const POOL_IDLE: Duration = Duration::from_millis(1500);

pub(crate) fn pinned_client(ca: &Path, host: &str, address: SocketAddr) -> Result<Client> {
    client_builder(ca, host, address)?
        .build()
        .map_err(|_| Failure("cannot initialize private HTTPS client"))
}

fn client_builder(ca: &Path, host: &str, address: SocketAddr) -> Result<reqwest::ClientBuilder> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let pem = fs::read(ca).map_err(|_| Failure("cannot read Fleet CA"))?;
    let fleet_ca = Certificate::from_pem_bundle(&pem).map_err(|_| Failure("invalid Fleet CA"))?;
    if fleet_ca.is_empty() {
        return Err(Failure("missing Fleet CA roots"));
    }
    Ok(Client::builder()
        .tls_certs_only(fleet_ca)
        .resolve(host, address)
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .http1_only()
        .pool_idle_timeout(Some(POOL_IDLE))
        .connect_timeout(Duration::from_secs(5)))
}

pub(crate) fn content_type(headers: &HeaderMap, expected: &str) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let Some(value) = values.next().and_then(|value| value.to_str().ok()) else {
        return false;
    };
    values.next().is_none()
        && value
            .split(';')
            .next()
            .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
        && identity_encoding(headers)
}

fn identity_encoding(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_ENCODING).iter();
    match (values.next(), values.next()) {
        (None, _) => true,
        (Some(value), None) => value
            .to_str()
            .is_ok_and(|value| value.trim().eq_ignore_ascii_case("identity")),
        _ => false,
    }
}

pub(crate) async fn read_body(mut response: Response, limit: usize) -> Result<Bytes> {
    let capacity = match response.content_length() {
        Some(len) if len > limit as u64 => {
            return Err(Failure("private response exceeded byte limit"));
        }
        Some(len) => usize::try_from(len).unwrap_or(0).min(limit),
        None => 0,
    };
    let mut body = Vec::with_capacity(capacity);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Failure("private response ended"))?
    {
        if chunk.len() > limit - body.len() {
            return Err(Failure("private response exceeded byte limit"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(body))
}

pub(crate) async fn drain_body(mut response: Response, limit: usize) -> Result<()> {
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(Failure("private response exceeded byte limit"));
    }
    let mut total = 0usize;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Failure("private response ended"))?
    {
        if chunk.len() > limit - total {
            return Err(Failure("private response exceeded byte limit"));
        }
        total += chunk.len();
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn fixture(address: SocketAddr) -> Upstream {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let origin_text = format!("http://{address}");
    Upstream {
        client: Client::builder().no_proxy().build().unwrap(),
        origin: Url::parse(&origin_text).unwrap(),
        origin_text,
        authority: address.to_string(),
        login: "fixture".to_owned(),
        browser_origin: "https://fixture.test".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_direct_and_enveloped_private_auth_success() {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct TestWire {
            audience: String,
        }
        let wrapped = br#"{"data":{"audience":"browser"}}"#;
        let direct = br#"{"audience":"browser"}"#;
        for body in [wrapped.as_slice(), direct.as_slice()] {
            let decoded = AuthResponse::<TestWire>::decode(body).unwrap();
            assert_eq!(decoded.audience, "browser");
        }
        assert!(AuthResponse::<TestWire>::decode(br#"{"error":{"code":"FORBIDDEN"}}"#).is_err());
    }

    #[test]
    fn content_type_allows_absent_or_identity_encoding_only() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/event-stream"),
        );
        assert!(content_type(&headers, "text/event-stream"));
        headers.insert(
            header::CONTENT_ENCODING,
            axum::http::HeaderValue::from_static("identity"),
        );
        assert!(content_type(&headers, "text/event-stream"));
        headers.append(
            header::CONTENT_ENCODING,
            axum::http::HeaderValue::from_static("identity"),
        );
        assert!(!content_type(&headers, "text/event-stream"));
        headers.insert(
            header::CONTENT_ENCODING,
            axum::http::HeaderValue::from_static("gzip"),
        );
        assert!(!content_type(&headers, "text/event-stream"));
    }

    #[tokio::test]
    async fn read_body_and_drain_body_enforce_content_length_and_budget() {
        let ok = axum::http::Response::builder()
            .header(header::CONTENT_LENGTH, "5")
            .body("hello")
            .unwrap();
        assert_eq!(read_body(ok.into(), 8).await.unwrap().as_ref(), b"hello");

        let too_large = axum::http::Response::builder()
            .header(header::CONTENT_LENGTH, "16")
            .body("x".repeat(16))
            .unwrap();
        assert!(read_body(too_large.into(), 8).await.is_err());

        let drain_ok = axum::http::Response::builder()
            .header(header::CONTENT_LENGTH, "5")
            .body("hello")
            .unwrap();
        assert!(drain_body(drain_ok.into(), 8).await.is_ok());

        let drain_over = axum::http::Response::builder()
            .header(header::CONTENT_LENGTH, "16")
            .body("x".repeat(16))
            .unwrap();
        assert!(drain_body(drain_over.into(), 8).await.is_err());
    }
}
