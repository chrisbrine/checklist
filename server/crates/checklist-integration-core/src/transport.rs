//! Edge-provided outbound HTTPS transport contract for external issue adapters.
use crate::{
    AttachmentSink, DownloadedAttachment, IntegrationProviderManifest, SourceError, SourceFuture,
};
#[derive(Clone)]
pub struct OutboundHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub max_response_bytes: u64,
    pub configured_host: Option<String>,
    pub scope_key: Option<String>,
    pub correlation_id: String,
    pub pass_through_redirects: bool,
}
impl OutboundHttpRequest {
    pub fn api(
        method: &str,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
        max_response_bytes: u64,
        correlation_id: String,
    ) -> Self {
        Self {
            method: method.to_owned(),
            url,
            headers,
            body,
            max_response_bytes,
            configured_host: None,
            scope_key: None,
            correlation_id,
            pass_through_redirects: true,
        }
    }
    pub fn attachment(
        url: String,
        headers: Vec<(String, String)>,
        max_response_bytes: u64,
        configured_host: Option<String>,
        correlation_id: String,
    ) -> Self {
        let mut r = Self::api(
            "GET",
            url,
            headers,
            None,
            max_response_bytes,
            correlation_id,
        );
        (r.configured_host, r.pass_through_redirects) = (configured_host, false);
        r
    }
    pub fn ensure_attachment_allowed(
        &self,
        manifest: &IntegrationProviderManifest,
        filename: &str,
        host: String,
    ) -> Result<(), SourceError> {
        if !manifest.url_allowed(&self.url, self.configured_host.as_deref()) {
            return Err(SourceError::AttachmentHostDisallowed {
                filename: filename.to_owned(),
                host,
            });
        }
        Ok(())
    }
}
pub fn check_attachment_url_allowed(
    manifest: &IntegrationProviderManifest,
    raw_url: &str,
    raw_host: Option<&str>,
    configured_host: Option<&str>,
    filename: &str,
) -> Result<String, SourceError> {
    let host = raw_host.map(str::to_ascii_lowercase).unwrap_or_default();
    if !manifest.url_allowed(raw_url, configured_host) {
        return Err(SourceError::AttachmentHostDisallowed {
            filename: filename.to_owned(),
            host,
        });
    }
    Ok(host)
}
pub fn deserialize_json_list_with_raw<T: serde::de::DeserializeOwned>(
    raw_list: Vec<serde_json::Value>,
    err_prefix: &str,
) -> Result<(Vec<T>, Vec<serde_json::Value>), SourceError> {
    let mut parsed = Vec::with_capacity(raw_list.len());
    for entry in &raw_list {
        let item = T::deserialize(entry).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("{err_prefix}: {err}"),
        })?;
        parsed.push(item);
    }
    Ok((parsed, raw_list))
}
pub fn rewrite_override_url(
    override_base: &str,
    host_prefix: Option<&str>,
    path: &str,
    query: Option<&str>,
) -> String {
    let pq = match query {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    };
    match host_prefix {
        Some(h) => format!("{override_base}/{h}{pq}"),
        None => format!("{override_base}{pq}"),
    }
}
impl std::fmt::Debug for OutboundHttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundHttpRequest")
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}
#[derive(Clone)]
pub struct OutboundHttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
impl std::fmt::Debug for OutboundHttpResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundHttpResponse")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}
pub trait OutboundHttp: Send + Sync {
    fn execute<'a>(
        &'a self,
        request: OutboundHttpRequest,
    ) -> SourceFuture<'a, Result<OutboundHttpResponse, SourceError>>;
    fn stream_attachment<'a>(
        &'a self,
        request: OutboundHttpRequest,
        filename: &'a str,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>>;
}
