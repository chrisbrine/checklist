//! Shared pagination, ETag, Retry-After, query encoding, JSON decoding, and outbound
//! attachment helpers for external issue adapters (GitHub, Gitea, Sentry).

use crate::{
    AttachmentSink, DownloadedAttachment, EdgeRequestContext, ExternalAttachmentRef,
    IntegrationProviderManifest, OutboundHttp, OutboundHttpRequest, SourceError,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use time::{Duration, OffsetDateTime};

/// Provider-neutral HTTP protocol helpers (zero network I/O).
pub struct ProviderHttp;

/// Parameters for streaming an external attachment through `OutboundHttp`.
pub struct OutboundAttachment<'a> {
    pub manifest: &'a IntegrationProviderManifest,
    pub outbound: &'a dyn OutboundHttp,
    pub ctx: &'a EdgeRequestContext,
    pub user_agent: &'a str,
    pub auth_header: Option<String>,
    pub configured_host: Option<&'a str>,
    pub attachment: &'a ExternalAttachmentRef,
    pub max_bytes: u64,
}

fn json_err(prefix: &str, err: impl std::fmt::Display) -> SourceError {
    SourceError::ProviderUnreachable { status: None, message: format!("{prefix}: {err}") }
}

impl ProviderHttp {
    pub fn decode_json<T: DeserializeOwned>(body: &[u8], prefix: &str) -> Result<T, SourceError> {
        serde_json::from_slice(body).map_err(|err| json_err(prefix, err))
    }

    pub fn decode_json_with_raw<T: DeserializeOwned>(body: &[u8], prefix: &str) -> Result<(T, Value), SourceError> {
        let raw: Value = Self::decode_json(body, prefix)?;
        let value = T::deserialize(&raw).map_err(|err| json_err(prefix, err))?;
        Ok((value, raw))
    }

    pub fn decode_json_list_with_raw<T: DeserializeOwned>(body: &[u8], allow_null: bool, prefix: &str) -> Result<(Vec<T>, Vec<Value>), SourceError> {
        let raw_list = if allow_null {
            Self::decode_json::<Option<Vec<Value>>>(body, prefix)?.unwrap_or_default()
        } else {
            Self::decode_json::<Vec<Value>>(body, prefix)?
        };
        let parsed = raw_list.iter().map(|e| T::deserialize(e).map_err(|err| json_err(prefix, err))).collect::<Result<Vec<_>, _>>()?;
        Ok((parsed, raw_list))
    }

    pub fn build_api_headers(mut base: Vec<(String, String)>, auth_header: Option<String>, if_none_match: Option<&str>, has_json_body: bool) -> Vec<(String, String)> {
        if let Some(auth) = auth_header { base.push(("authorization".into(), auth)); }
        if let Some(etag) = if_none_match { base.push(("if-none-match".into(), etag.to_owned())); }
        if has_json_body { base.push(("content-type".into(), "application/json".into())); }
        base
    }

    pub async fn stream_attachment_outbound(spec: OutboundAttachment<'_>, sink: &mut dyn AttachmentSink) -> Result<DownloadedAttachment, SourceError> {
        let mut headers = vec![("user-agent".into(), spec.user_agent.to_owned())];
        if spec.attachment.requires_provider_auth && let Some(auth) = spec.auth_header {
            headers.push(("authorization".into(), auth));
        }
        let req = OutboundHttpRequest::attachment(
            spec.attachment.download_url.clone(), headers, spec.max_bytes,
            spec.configured_host.map(str::to_owned), spec.ctx.correlation_id.clone(),
        );
        let host = Self::extract_http_host(&spec.attachment.download_url).unwrap_or_default();
        req.ensure_attachment_allowed(spec.manifest, &spec.attachment.filename, host)?;
        spec.outbound.stream_attachment(req, &spec.attachment.filename, sink).await
    }

    pub fn parse_retry_after(retry_after: Option<&str>, reset_epoch: Option<&str>, now: OffsetDateTime) -> Option<OffsetDateTime> {
        const MAX_UNIX_SECS: f64 = 253_402_300_799.0;
        let raw = retry_after.map(str::trim);
        let from_secs = raw.and_then(|t| t.parse::<i64>().ok()).map(|s| now + Duration::seconds(s.max(1)));
        let from_date = raw.and_then(crate::edge_helpers::parse_http_date);
        let from_reset = reset_epoch.map(str::trim)
            .and_then(|r| r.parse::<i64>().ok().or_else(|| {
                let f = r.parse::<f64>().ok()?;
                (f.is_finite() && (0.0..=MAX_UNIX_SECS).contains(&f)).then(|| f.ceil() as i64)
            }))
            .and_then(|secs| OffsetDateTime::from_unix_timestamp(secs).ok());
        from_secs.or(from_date).or(from_reset)
    }

    pub fn parse_link_next_page(link: &str) -> Option<u32> {
        link.split(',').find_map(|entry| {
            let mut parts = entry.split(';').map(str::trim);
            let target = parts.next()?.trim_matches(['<', '>']);
            parts.any(|p| p.eq_ignore_ascii_case("rel=\"next\"")).then(|| extract_query_param(target, "page"))?.and_then(|v| v.parse().ok())
        })
    }

    pub fn compute_next_page(link: Option<&str>, total_count: Option<&str>, current_page: u32, page_limit: u32, returned_count: usize) -> Option<u32> {
        if let Some(next) = link.and_then(Self::parse_link_next_page) { return Some(next); }
        let total = total_count?.trim().parse::<u64>().ok()?;
        let seen = u64::from(current_page).saturating_mul(u64::from(page_limit));
        (seen < total && returned_count > 0).then_some(current_page + 1)
    }

    pub fn parse_sentry_next_cursor(link: &str) -> Option<String> {
        link.split(',').find_map(|e| parse_sentry_link_entry(e.trim()))
    }

    pub fn extract_http_host(url: &str) -> Option<String> {
        let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
        let auth = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
        let Some(inner) = auth.strip_prefix('[') else {
            let h = auth.split(':').next()?;
            return (!h.is_empty()).then(|| h.to_ascii_lowercase());
        };
        let (addr, tail) = inner.split_once(']')?;
        let valid = !addr.is_empty() && (tail.is_empty() || tail.starts_with(':'));
        valid.then(|| format!("[{}]", addr.to_ascii_lowercase()))
    }

    pub fn percent_encode(input: &str) -> String { percent_encode_str(input) }

    pub fn encode_query_string(params: &[(&str, String)]) -> String {
        params.iter().map(|(k, v)| format!("{k}={}", Self::percent_encode(v))).collect::<Vec<_>>().join("&")
    }

    pub fn classify_unauthorized(detail: String, observed_at: OffsetDateTime, expires_at: Option<OffsetDateTime>) -> SourceError {
        let expired = detail.to_ascii_lowercase().contains("expired") || expires_at.is_some_and(|exp| exp <= observed_at);
        if expired { SourceError::CredentialExpired { expired_at: expires_at, message: detail } }
        else { SourceError::CredentialRejected { message: detail } }
    }
}

fn percent_encode_str(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.extend([
                '%',
                char::from(HEX[(b >> 4) as usize]),
                char::from(HEX[(b & 0xf) as usize]),
            ]);
        }
    }
    out
}

fn extract_query_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1.split('#').next()?;
    query.split('&').find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k == name && !v.is_empty()).then(|| percent_decode(v))
    })
}

fn parse_sentry_link_entry(entry: &str) -> Option<String> {
    let mut parts = entry.split(';').map(str::trim);
    let url = parts.next()?.trim_matches(['<', '>']);
    let (mut is_next, mut has_results, mut cursor) = (false, false, None);
    for (k, v) in parts.filter_map(|p| p.split_once('=')) {
        let v = v.trim().trim_matches('"');
        match k.trim().to_ascii_lowercase().as_str() {
            "rel" => is_next = v.eq_ignore_ascii_case("next"),
            "results" => has_results = v.eq_ignore_ascii_case("true"),
            "cursor" if !v.is_empty() => cursor = Some(v.to_owned()),
            _ => {}
        }
    }
    (is_next && has_results)
        .then(|| cursor.or_else(|| extract_query_param(url, "cursor")))
        .flatten()
}

fn percent_decode(input: &str) -> String {
    let (bytes, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|s| std::str::from_utf8(s).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        if let Some(val) = hex {
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_retry_after_hardens_non_finite_and_negative_reset_floats() {
        let now = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();
        for bad in ["NaN", "inf", "-inf", "Infinity", "-1.5", "1e300"] {
            assert_eq!(ProviderHttp::parse_retry_after(None, Some(bad), now), None, "{bad}");
        }
        assert_eq!(ProviderHttp::parse_retry_after(None, Some("1700000010.2"), now), OffsetDateTime::from_unix_timestamp(1_700_000_011).ok());
        assert_eq!(ProviderHttp::parse_retry_after(None, Some("1700000010"), now), OffsetDateTime::from_unix_timestamp(1_700_000_010).ok());
    }

    #[test]
    fn extract_http_host_handles_ipv6_brackets_and_ports() {
        assert_eq!(ProviderHttp::extract_http_host("https://Example.COM:8443/a/b"), Some("example.com".into()));
        assert_eq!(ProviderHttp::extract_http_host("https://[::1]:8443/a"), Some("[::1]".into()));
        assert_eq!(ProviderHttp::extract_http_host("http://[2001:DB8::1]/path?q=1"), Some("[2001:db8::1]".into()));
        assert_eq!(ProviderHttp::extract_http_host("https://user@[::1]:443/x"), Some("[::1]".into()));
        for bad in ["https://[::1/path", "https://[]/path", "https://[::1]junk/path", "https:///path"] {
            assert_eq!(ProviderHttp::extract_http_host(bad), None, "{bad}");
        }
    }
}
