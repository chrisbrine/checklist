//! Scoped upload/download and pinned-origin signed object transfer builders for `DesktopTransport`.

use crate::api_path::{parse_api_path, validate_upload_token};
use crate::error::{DesktopError, DesktopResult};
use crate::transport::DesktopTransport;
use crate::transport_requests::{attach_range, build_checked, parse_signed_transfer_url};
use checklist_client_transport::http::origin_request;
use checklist_wire::browser_write::{LARGE_COMMAND_BODY_LIMIT, browser_upload_put};
use reqwest::header::{self, HeaderValue};
use reqwest::{Method, Request};

impl DesktopTransport {
    /// Build a pinned-origin staged binary PUT request (`/v1/web/projects/<sel>/uploads/<uuid>`).
    pub fn build_scoped_upload_request(
        &self,
        path: &str,
        upload_token: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> DesktopResult<Request> {
        if browser_upload_put(path).is_none() {
            return Err(DesktopError::ScopeDenied("unsupported scoped upload path"));
        }
        validate_upload_token(upload_token)?;
        if bytes.len() > LARGE_COMMAND_BODY_LIMIT {
            return Err(DesktopError::InvalidProtocol("upload exceeds desktop limit"));
        }
        let parsed = parse_api_path(path)?;
        let refs: Vec<&str> = parsed.segments.iter().map(String::as_str).collect();
        let mime = HeaderValue::from_str(content_type)
            .map_err(|_| DesktopError::InvalidProtocol("invalid upload content type"))?;
        let mut token = HeaderValue::from_str(upload_token)
            .map_err(|_| DesktopError::InvalidProtocol("invalid upload token"))?;
        token.set_sensitive(true);
        let builder = origin_request(
            &self.clients.single_use,
            &self.origin_url,
            Method::PUT,
            &refs,
            &[],
        )
        .header(header::CONTENT_TYPE, mime)
        .header("x-checklist-upload-token", token)
        .header(header::CACHE_CONTROL, "no-store")
        .body(bytes);
        build_checked(self.attach_auth(builder), &self.origin_url)
    }

    /// Build a pinned-origin scoped GET download request over a validated Checklist `/v1/...` path.
    pub fn build_scoped_download_request(
        &self,
        path_and_query: &str,
        range: Option<&str>,
    ) -> DesktopResult<Request> {
        let parsed = parse_api_path(path_and_query)?;
        let refs: Vec<&str> = parsed.segments.iter().map(String::as_str).collect();
        let builder = origin_request(
            &self.clients.pooled,
            &self.origin_url,
            Method::GET,
            &refs,
            &parsed.query,
        )
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::CACHE_CONTROL, "no-store");
        let builder = attach_range(self.attach_auth(builder), range)?;
        build_checked(builder, &self.origin_url)
    }

    /// Build a host-side managed-object PUT against a server-signed URL pinned to `AppConfig`.
    pub fn build_upload_request(
        &self,
        signed_upload_url: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> DesktopResult<Request> {
        let url = parse_signed_transfer_url(signed_upload_url, &self.config)?;
        if bytes.len() > LARGE_COMMAND_BODY_LIMIT {
            return Err(DesktopError::InvalidProtocol("upload exceeds desktop limit"));
        }
        let mime = HeaderValue::from_str(content_type)
            .map_err(|_| DesktopError::InvalidProtocol("invalid upload content type"))?;
        self.clients
            .object
            .put(url)
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, "no-store")
            .body(bytes)
            .build()
            .map_err(|_| DesktopError::InvalidProtocol("failed to construct upload request"))
    }

    /// Build a host-side managed-object GET against a server-signed URL pinned to `AppConfig`.
    pub fn build_download_request(
        &self,
        signed_download_url: &str,
        range: Option<&str>,
    ) -> DesktopResult<Request> {
        let url = parse_signed_transfer_url(signed_download_url, &self.config)?;
        let builder = self
            .clients
            .object
            .get(url)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::CACHE_CONTROL, "no-store");
        attach_range(builder, range)?
            .build()
            .map_err(|_| DesktopError::InvalidProtocol("failed to construct download request"))
    }
}
