use super::{BAD_GATEWAY, OBJECT_AUTHORITY, request::Range};
use crate::admission;
use axum::http::{StatusCode, header};
use checklist_domain::{
    browser_media::{Lease, Resolved, Selector, sha256_valid},
    browser_selector,
};
use reqwest::{Client, Response, Url};
use std::collections::BTreeMap;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const GRANT: &str = "x-checklist-grant";
const BUCKET: &str = "checklist-managed";

pub(super) fn check_lease(
    lease: &Lease,
    selector: &Selector,
    resolved: &Resolved,
    range: Option<Range>,
) -> Result<(), StatusCode> {
    let (_, version, sha256) = selector.exact();
    let exact = (
        lease.object_version,
        lease.sha256.as_str(),
        lease.representation,
        lease.content_type.as_str(),
    );
    let expected = (
        version,
        sha256,
        resolved.representation,
        resolved.content_type.as_str(),
    );
    if exact != expected || &lease.selector != selector || !binding_valid(lease, selector) {
        return Err(BAD_GATEWAY);
    }
    check_extent(lease, resolved.size, range)?;
    check_expiry(lease)?;
    Ok(())
}

fn binding_valid(lease: &Lease, selector: &Selector) -> bool {
    let selected_id = match selector {
        Selector::ProjectIcon { object_id, .. } => Some(object_id),
        Selector::MediaOriginal { reference_id, .. } => Some(reference_id),
        Selector::Attachment { .. } => None,
    };
    !lease.object_id.is_nil()
        && !lease.grant_id.is_nil()
        && selected_id.is_none_or(|id| lease.object_id.to_string() == *id)
        && lease
            .transfer
            .headers
            .get(GRANT)
            .is_some_and(|id| lease.grant_id.to_string() == *id)
}

fn check_extent(lease: &Lease, size: u64, range: Option<Range>) -> Result<(), StatusCode> {
    let (offset, length) = range.map_or((0, size), |r| (r.start, r.length()));
    let extent = (lease.size, lease.offset, lease.length, lease.eof);
    let prefix_limit = checklist_domain::browser_media::FORMAT_BYTES.min(size as usize);
    let range_proof = match range {
        Some(_) => lease.chunk_sha256.as_deref().is_some_and(sha256_valid),
        None => lease.chunk_sha256.is_none() && lease.format_prefix.is_none(),
    };
    if extent != (size, offset, length, offset + length == size)
        || !range_proof
        || lease
            .format_prefix
            .as_ref()
            .is_some_and(|prefix| prefix.len() != prefix_limit)
    {
        return Err(BAD_GATEWAY);
    }
    Ok(())
}

fn check_expiry(lease: &Lease) -> Result<(), StatusCode> {
    let expires = OffsetDateTime::parse(&lease.expires_at, &Rfc3339).map_err(|_| BAD_GATEWAY)?;
    let remaining = (expires - OffsetDateTime::now_utc()).whole_milliseconds();
    if lease.transfer.expires_at != lease.expires_at || !(1..=31_000).contains(&remaining) {
        return Err(BAD_GATEWAY);
    }
    Ok(())
}

pub(super) async fn fetch(
    client: &Client,
    lease: &Lease,
    selector: &Selector,
    range: Option<Range>,
) -> Result<Response, StatusCode> {
    let url = signed_url(&lease.transfer.url, selector)?;
    let signed_range = range.map(Range::header);
    if !signed_query(&url, range.is_some()) {
        return Err(BAD_GATEWAY);
    }
    let mut bearer = signed_headers(&lease.transfer.headers, signed_range.as_deref())?;
    bearer.set_sensitive(true);
    let mut request = client.get(url).header(GRANT, bearer);
    if let Some(range) = signed_range {
        request = request.header(header::RANGE, range);
    }
    let reply = request
        .header(header::CONNECTION, "close")
        .send()
        .await
        .map_err(|_| BAD_GATEWAY)?;
    match reply.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(reply.status()),
        _ => (),
    }
    check_response(&reply, lease, range)?;
    Ok(reply)
}

fn signed_url(raw: &str, selection: &Selector) -> Result<Url, StatusCode> {
    if !raw.starts_with(&format!("https://{OBJECT_AUTHORITY}/")) || raw.len() > 8192 {
        return Err(BAD_GATEWAY);
    }
    let url = Url::parse(raw).map_err(|_| BAD_GATEWAY)?;
    if url.as_str() != raw
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !managed_path(url.path(), selection)
    {
        return Err(BAD_GATEWAY);
    }
    Ok(url)
}

fn managed_path(path: &str, selection: &Selector) -> bool {
    let segments: Vec<_> = path.split('/').collect();
    let ["", bucket, "projects", project, key @ ..] = segments.as_slice() else {
        return false;
    };
    let (selector, version, _) = selection.exact();
    let Some(project_id) = browser_selector::decode(selector) else {
        return false;
    };
    *bucket == BUCKET
        && *project == encode_segment(&project_id)
        && managed_key(key, selection, &format!("v{version}"))
        && key.iter().all(|segment| valid_segment(segment))
}

fn managed_key(key: &[&str], selection: &Selector, version: &str) -> bool {
    match (selection, key) {
        (Selector::Attachment { ticket_id, .. }, ["tickets", ticket, _, _, v, _]) => {
            *ticket == encode_segment(ticket_id) && *v == version
        }
        (
            Selector::MediaOriginal { .. },
            ["tickets", _, "media", _, v, _] | ["shared", "media", _, v, _],
        )
        | (Selector::ProjectIcon { .. }, ["shared", "project_icon", _, v, _]) => *v == version,
        _ => false,
    }
}

fn unescaped(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte)
}

fn encode_segment(value: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if unescaped(byte) {
            encoded.push(char::from(byte));
        } else {
            write!(encoded, "%{byte:02X}").expect("encode managed path");
        }
    }
    encoded
}

pub(super) fn valid_segment(segment: &str) -> bool {
    if segment.is_empty() || matches!(segment, "." | "..") {
        return false;
    }
    let mut bytes = segment.bytes();
    while let Some(byte) = bytes.next() {
        if unescaped(byte) {
            continue;
        }
        if byte != b'%'
            || !encoded_byte(&mut bytes)
                .is_some_and(|b| !unescaped(b) && !b.is_ascii_control() && !b"/%\\".contains(&b))
        {
            return false;
        }
    }
    true
}

fn encoded_byte(bytes: &mut std::str::Bytes<'_>) -> Option<u8> {
    fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    Some(nibble(bytes.next()?)? * 16 + nibble(bytes.next()?)?)
}

fn signed_query(url: &Url, ranged: bool) -> bool {
    if !canonical_query_names(url) {
        return false;
    }
    let mut fields = BTreeMap::new();
    for (key, value) in url.query_pairs() {
        if fields
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return false;
        }
    }
    query_fields(&fields, ranged)
}

fn query_fields(fields: &BTreeMap<String, String>, ranged: bool) -> bool {
    let field = |key| fields.get(key).map(String::as_str);
    let headers = if ranged {
        "host;range;x-checklist-grant"
    } else {
        "host;x-checklist-grant"
    };
    let operation = field("x-id");
    fields.len() == 6 + usize::from(operation.is_some())
        && matches!(operation, None | Some("GetObject"))
        && field("X-Amz-Algorithm") == Some("AWS4-HMAC-SHA256")
        && field("X-Amz-Credential").is_some_and(|value| value.ends_with("/s3/aws4_request"))
        && field("X-Amz-Date").is_some_and(|value| value.len() == 16 && value.ends_with('Z'))
        && field("X-Amz-Expires")
            .and_then(|value| value.parse::<u64>().ok())
            .is_some_and(|value| (1..=30).contains(&value))
        && field("X-Amz-SignedHeaders") == Some(headers)
        && field("X-Amz-Signature").is_some_and(sha256_valid)
}

fn canonical_query_names(url: &Url) -> bool {
    let Some(raw) = url.query() else {
        return false;
    };
    raw.split('&').all(canonical_query_field)
}

fn canonical_query_field(field: &str) -> bool {
    field
        .split_once('=')
        .is_some_and(|(name, _)| name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn signed_headers(
    headers: &BTreeMap<String, String>,
    range: Option<&str>,
) -> Result<axum::http::HeaderValue, StatusCode> {
    if headers.len() != 1 + usize::from(range.is_some())
        || headers.get("range").map(String::as_str) != range
    {
        return Err(BAD_GATEWAY);
    }
    let grant = headers.get(GRANT).ok_or(BAD_GATEWAY)?;
    axum::http::HeaderValue::from_str(grant).map_err(|_| BAD_GATEWAY)
}

pub(super) fn check_response(
    reply: &Response,
    lease: &Lease,
    range: Option<Range>,
) -> Result<(), StatusCode> {
    let headers = reply.headers();
    let single = |name| admission::singleton(headers, name).map_err(|_| BAD_GATEWAY);
    let expected = if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let content_range = range.map(|range| range.content_range(lease.size));
    if reply.status() != expected
        || single("content-length")? != Some(&lease.length.to_string())
        || single("content-range")? != content_range.as_deref()
        || single("content-type")?
            .is_some_and(|mime| mime != "application/octet-stream" && mime != lease.content_type)
        || headers.contains_key(header::CONTENT_ENCODING)
        || headers.contains_key(header::TRANSFER_ENCODING)
    {
        return Err(BAD_GATEWAY);
    }
    Ok(())
}
