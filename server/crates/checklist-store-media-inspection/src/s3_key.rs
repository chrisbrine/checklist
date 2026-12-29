//! Pure S3 bucket, object locator, backup path, and byte-range validation helpers.

mod codec;
pub use codec::{
    BoundedPrefixReader, ComputedRange, build_s3_bucket, compute_read_range, copy_stream_buffered,
    hex_decode_sha256, hex_encode, is_loopback_host, issuer_roles, kind_max_bytes,
    kind_valid_scope, leased_byte_count, parse_single_age_key_line, valid_ascii_graphic,
    valid_origin_url,
};

use std::fmt::Write as _;

const MAX_READ_RANGE_SPAN: u64 = 8 * 1024 * 1024;

pub fn valid_locator(bucket: &str, key: &str) -> bool {
    valid_bucket_alias(bucket)
        && key.len() <= 1024
        && key.split('/').all(valid_segment)
        && key.bytes().map(escaped_width).sum::<usize>() <= 1024
}

/// Garage bucket aliases admit lowercase ASCII, digits, and interior hyphens.
pub fn valid_bucket_alias(name: &str) -> bool {
    let bytes = name.as_bytes();
    let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (3..=63).contains(&bytes.len())
        && word(bytes[0])
        && word(bytes[bytes.len() - 1])
        && bytes.iter().all(|&b| word(b) || b == b'-')
}

pub fn encoded_copy_source(bucket: &str, key: &str) -> String {
    let mut path = String::with_capacity(bucket.len() + key.len() + 1);
    path.push_str(bucket);
    path.push('/');
    for byte in key.bytes() {
        if escaped_width(byte) == 1 {
            path.push(char::from(byte));
        } else {
            write!(path, "%{byte:02X}").expect("write to string");
        }
    }
    path
}

pub fn route_matches(bucket: &str, key: &str, request_path: &str) -> bool {
    request_path
        .strip_prefix('/')
        .is_some_and(|rest| rest == encoded_copy_source(bucket, key))
}

pub fn staging_upload_segment(key: &str) -> Option<&str> {
    let mut parts = key.split('/');
    if parts.next()? != "staging" {
        return None;
    }
    let id = parts.next()?;
    (is_canonical_uuid(id) && parts.next().is_some() && parts.next().is_none()).then_some(id)
}

pub fn is_final_managed_key(key: &str) -> bool {
    let parts: Vec<_> = key.split('/').collect();
    let (version, kind) = match parts.as_slice() {
        ["projects", _, "tickets", _, kind, _, version, _]
        | ["projects", _, "shared", kind, _, version, _] => (version, kind),
        _ => return false,
    };
    !kind.is_empty()
        && version.strip_prefix('v').is_some_and(|version| {
            !version.starts_with('0')
                && version.parse::<u64>().is_ok_and(|n| n > 0)
                && version.bytes().all(|byte| byte.is_ascii_digit())
        })
}

pub fn is_import_blob_key(key: &str) -> bool {
    let parts: Vec<_> = key.split('/').collect();
    matches!(
        parts.as_slice(),
        ["system", "imports", incarnation, manifest, blob]
            if is_canonical_uuid(incarnation)
                && is_lowercase_sha256(manifest)
                && is_lowercase_sha256(blob)
    )
}

pub fn bucket_allows(
    managed: &str,
    exports: &str,
    bucket: &str,
    key: &str,
    is_put: bool,
    has_range: bool,
) -> bool {
    if is_put {
        return bucket == managed && staging_upload_segment(key).is_some();
    }
    (bucket == managed && is_final_managed_key(key))
        || (bucket == exports && !has_range && is_portable_key(key))
}

fn is_portable_key(key: &str) -> bool {
    matches!(
        key.split('/').collect::<Vec<_>>().as_slice(),
        ["portable", _, _]
    )
}

pub fn managed_final_key(
    project: &str,
    ticket: Option<&str>,
    kind: &str,
    series: &str,
    version: i64,
    name: &str,
) -> Option<String> {
    if project.contains('/') || ticket.is_some_and(|id| id.contains('/')) || name.contains('/') {
        return None;
    }
    let scope = match ticket {
        Some(ticket) => format!("projects/{project}/tickets/{ticket}"),
        None => format!("projects/{project}/shared"),
    };
    Some(format!("{scope}/{kind}/{series}/v{version}/{name}"))
}

pub fn managed_requirement_key<'a>(
    project: &str,
    task_id: Option<&str>,
    relative_path: &'a str,
    catalog_key: Option<&'a str>,
    is_catalog: bool,
) -> Option<&'a str> {
    if is_catalog {
        return relative_path
            .starts_with("objects/backup-catalogs/")
            .then_some(catalog_key)
            .flatten();
    }
    let prefix = match task_id {
        Some(t) if !t.contains('/') => format!("projects/{project}/tickets/{t}"),
        None => format!("projects/{project}/shared"),
        Some(_) => return None,
    };
    let tail = (!project.contains('/'))
        .then(|| relative_path.strip_prefix(&prefix))
        .flatten()?;
    (tail.is_empty() || tail.starts_with('/')).then_some(relative_path)
}

pub fn parse_backup_key(key: &str) -> Option<([&str; 4], usize, &str)> {
    if let Some(path) = key.strip_prefix("system/backups/") {
        let (gen_id, rest) = path.split_once('/')?;
        let (kind, name) = rest.split_once('/')?;
        if !is_canonical_uuid(gen_id)
            || !is_canonical_uuid(name)
            || !matches!(kind, "database" | "managed" | "manifest")
        {
            return None;
        }
        return Some((["system", "backups", gen_id, kind], 4, name));
    }
    let path = key.strip_prefix("system/objects/")?;
    let (object_id, digest) = path.split_once('/')?;
    if !is_canonical_uuid(object_id) || !is_lowercase_sha256(digest) {
        return None;
    }
    Some((["system", "objects", object_id, ""], 3, digest))
}

fn is_canonical_uuid(part: &str) -> bool {
    let b = part.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &ch)| match i {
            8 | 13 | 18 | 23 => ch == b'-',
            _ => ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch),
        })
}

pub(super) fn is_lowercase_sha256(part: &str) -> bool {
    part.len() == 64
        && part
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn valid_read_range(start: u64, end: u64) -> bool {
    end.checked_sub(start)
        .is_some_and(|diff| diff < MAX_READ_RANGE_SPAN)
}

pub fn range_header(start: u64, end: u64) -> String {
    format!("bytes={start}-{end}")
}

pub fn content_range_header(start: u64, end: u64, total: u64) -> String {
    format!("bytes {start}-{end}/{total}")
}

fn escaped_width(byte: u8) -> usize {
    if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
        1
    } else {
        3
    }
}

fn valid_segment(part: &str) -> bool {
    (1..=255).contains(&part.len())
        && part != "."
        && part != ".."
        && !part.contains(['%', '\\'])
        && !part.chars().any(char::is_control)
}
