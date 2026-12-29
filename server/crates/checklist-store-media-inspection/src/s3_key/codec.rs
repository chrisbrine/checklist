//! Pure standard-library hex, URL/origin, byte-range, and bounded reader helpers.

use super::is_lowercase_sha256;
use object_store::aws::{AmazonS3, AmazonS3Builder};
use std::fmt::Write as _;
use std::io::{self, ErrorKind, Read, Write};
use std::net::IpAddr;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub fn hex_encode(digest: &[u8]) -> String {
    digest
        .iter()
        .fold(String::with_capacity(digest.len() * 2), |mut text, byte| {
            write!(text, "{byte:02x}").expect("write to string");
            text
        })
}

pub fn hex_decode_sha256(digest: &str) -> Option<[u8; 32]> {
    if !is_lowercase_sha256(digest) {
        return None;
    }
    let mut bytes = [0; 32];
    for (i, value) in bytes.iter_mut().enumerate() {
        *value = u8::from_str_radix(&digest[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

pub type ComputedRange = (u64, u64, Option<(u64, u64)>);

pub fn valid_origin_url(
    scheme: &str,
    path: &str,
    ascii_origin: &str,
    raw: &str,
    clean_authority: bool,
) -> bool {
    matches!(scheme, "http" | "https")
        && clean_authority
        && path == "/"
        && ascii_origin == raw.trim_end_matches('/')
}

pub fn issuer_roles(capability: &str) -> &'static [&'static str] {
    match capability {
        "project_list" => &["worker", "reviewer", "orchestrator"],
        "attachment_read" | "attachment_read_release" => &["worker", "reviewer"],
        "review_evidence_add" => &["reviewer"],
        _ => &["worker"],
    }
}

pub fn kind_max_bytes(kind: &str, default_max: u64) -> u64 {
    match kind {
        "project_icon" => 5 * 1024 * 1024,
        "source_capture" => 1024 * 1024 * 1024,
        _ => default_max,
    }
}

pub fn kind_valid_scope(kind: &str, has_ticket: bool, owner: bool, capability: &str) -> bool {
    match kind {
        "attachment" | "evidence" | "source_capture" => has_ticket,
        "project_icon" => !has_ticket && (owner || capability == "project_icon_import"),
        "project_import" => !has_ticket,
        "media" => true,
        _ => false,
    }
}

pub fn build_s3_bucket(
    (endpoint, allow_http): (&str, bool),
    region: &str,
    bucket: &str,
    access_key: &str,
    secret_key: &str,
) -> Result<AmazonS3, &'static str> {
    if !valid_s3_bucket_name(bucket) {
        return Err("invalid CHECKLIST_S3_BUCKET");
    }
    for (value, error) in [
        (region, "invalid CHECKLIST_S3_REGION"),
        (access_key, "invalid CHECKLIST_S3_ACCESS_KEY"),
        (secret_key, "invalid CHECKLIST_S3_SECRET_KEY"),
    ] {
        // Require plain HTTP header text (printable ASCII) without controls or tabs.
        if value.trim().is_empty() || !value.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return Err(error);
        }
    }
    AmazonS3Builder::new()
        .with_endpoint(endpoint)
        .with_region(region)
        .with_bucket_name(bucket)
        .with_access_key_id(access_key)
        .with_secret_access_key(secret_key)
        .with_allow_http(allow_http)
        .build()
        .map_err(|_| "invalid Checklist S3 configuration")
}

fn valid_s3_bucket_name(name: &str) -> bool {
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = name.as_bytes();
    if !(3..=63).contains(&bytes.len())
        || !is_alnum(bytes[0])
        || !is_alnum(bytes[bytes.len() - 1])
        || !bytes
            .iter()
            .all(|&b| is_alnum(b) || matches!(b, b'-' | b'.'))
        || name.contains("..")
    {
        return false;
    }
    !(bytes.iter().filter(|&&b| b == b'.').count() == 3
        && bytes.iter().all(|&b| b.is_ascii_digit() || b == b'.'))
}

pub fn is_loopback_host(host: &str) -> bool {
    host.trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub fn valid_ascii_graphic(values: &[&str]) -> bool {
    values
        .iter()
        .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_graphic()))
}

pub fn parse_single_age_key_line(text: &str) -> Option<&str> {
    let mut keys = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let id = keys.next()?;
    keys.next().is_none().then_some(id)
}

pub fn leased_byte_count(
    owner: bool,
    range: Option<(u64, u64)>,
    object_size: u64,
    object_digest: &str,
    lease: (u64, u64, &str),
) -> Option<u64> {
    let (lease_offset, lease_length, lease_sha256) = lease;
    let bytes = range.map_or(object_size, |(start, end)| end - start + 1);
    let ok = (bytes > 0 || owner)
        && lease_length == bytes
        && lease_offset == range.map_or(0, |(start, _)| start)
        && lease_sha256 == object_digest;
    ok.then_some(bytes)
}

/// Returns `Ok((offset, length, optional_range))`, or `Err(Some(limit))` for too-large
/// and `Err(None)` for invalid range arguments.
pub fn compute_read_range(
    owner_limit: Option<u64>,
    max_range: u64,
    size: u64,
    requested: Option<(u64, u64)>,
) -> Result<ComputedRange, Option<u64>> {
    let Some((offset, length)) = requested else {
        let limit = owner_limit.unwrap_or(max_range);
        if size > limit {
            return Err(Some(limit));
        }
        let range = if owner_limit.is_some() || size == 0 {
            None
        } else {
            Some((0, size - 1))
        };
        return Ok((0, size, range));
    };
    if !(1..=max_range).contains(&length) || (offset >= size && (offset != 0 || size != 0)) {
        return Err(None);
    }
    let length = length.min(size - offset);
    let range = (length > 0).then_some((offset, offset + length - 1));
    Ok((offset, length, range))
}

pub fn copy_stream_buffered(
    src: &mut impl Read,
    dst: &mut impl Write,
    cap: usize,
) -> io::Result<()> {
    let mut buf = vec![0u8; cap];
    while let n @ 1.. = src.read(&mut buf)? {
        dst.write_all(&buf[..n])?;
    }
    Ok(())
}

pub struct BoundedPrefixReader<R> {
    inner: R,
    done: Arc<AtomicBool>,
    rem: usize,
}

impl<R> BoundedPrefixReader<R> {
    pub fn new(inner: R, limit: usize) -> (Self, Arc<AtomicBool>) {
        let done = Arc::new(AtomicBool::new(false));
        (
            Self {
                inner,
                done: done.clone(),
                rem: limit,
            },
            done,
        )
    }
}

impl<R: Read> Read for BoundedPrefixReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let cap = match (self.done.load(Ordering::Relaxed), self.rem) {
            (true, _) => buf.len(),
            (false, 0) => return Err(ErrorKind::InvalidData.into()),
            (false, rem) => buf.len().min(rem),
        };
        let n = self.inner.read(&mut buf[..cap])?;
        if !self.done.load(Ordering::Relaxed) {
            self.rem -= n;
        }
        Ok(n)
    }
}
