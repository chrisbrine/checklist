use super::Error;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Actual Garage key bytes. The S3 client escapes each UTF-8 segment in the wire path.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "LocatorFields")]
pub struct Locator {
    bucket: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocatorFields {
    bucket: String,
    key: String,
}

impl TryFrom<LocatorFields> for Locator {
    type Error = Error;

    fn try_from(fields: LocatorFields) -> Result<Self, Error> {
        Self::new(&fields.bucket, &fields.key)
    }
}

impl Locator {
    pub fn new(bucket: &str, key: &str) -> Result<Self, Error> {
        if !alias(bucket)
            || key.len() > 1024
            || key.split('/').any(|part| !segment(part))
            || key.bytes().map(escaped_width).sum::<usize>() > 1024
        {
            return Err(Error::InvalidKey);
        }
        Ok(Self {
            bucket: bucket.into(),
            key: key.into(),
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn staging_upload(&self) -> Option<Uuid> {
        let mut parts = self.key.split('/');
        if parts.next()? != "staging" {
            return None;
        }
        let id = parts.next()?;
        let uuid = Uuid::parse_str(id).ok()?;
        (uuid.to_string() == id && parts.next().is_some() && parts.next().is_none()).then_some(uuid)
    }

    pub fn is_final_managed(&self) -> bool {
        let parts: Vec<_> = self.key.split('/').collect();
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

    pub fn is_portable(&self) -> bool {
        matches!(
            self.key.split('/').collect::<Vec<_>>().as_slice(),
            ["portable", _, _]
        )
    }

    pub(crate) fn route_matches(&self, request_path: &str) -> bool {
        let mut canonical = format!("/{}", self.bucket);
        for part in self.key.split('/') {
            canonical.push('/');
            for byte in part.bytes() {
                if escaped_width(byte) == 1 {
                    canonical.push(char::from(byte));
                } else {
                    use std::fmt::Write as _;
                    write!(canonical, "%{byte:02X}").expect("write to string");
                }
            }
        }
        request_path == canonical
    }
}

fn escaped_width(byte: u8) -> usize {
    if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
        1
    } else {
        3
    }
}

fn segment(part: &str) -> bool {
    (1..=255).contains(&part.len())
        && part != "."
        && part != ".."
        && !part.contains(['%', '\\'])
        && !part.chars().any(char::is_control)
}

// Garage bucket aliases admit lowercase ASCII, digits and interior hyphens.
fn alias(name: &str) -> bool {
    let bytes = name.as_bytes();
    let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (3..=63).contains(&bytes.len())
        && word(bytes[0])
        && word(bytes[bytes.len() - 1])
        && bytes.iter().all(|&b| word(b) || b == b'-')
}

#[derive(Clone)]
pub struct BucketNames {
    managed: String,
    exports: String,
}

impl BucketNames {
    pub fn new(managed: &str, exports: &str) -> Result<Self, Error> {
        if !alias(managed) || !alias(exports) || managed == exports {
            return Err(Error::InvalidConfiguration);
        }
        Ok(Self {
            managed: managed.into(),
            exports: exports.into(),
        })
    }

    pub fn managed(&self) -> &str {
        &self.managed
    }

    pub fn exports(&self) -> &str {
        &self.exports
    }

    pub fn allows(&self, locator: &Locator, transfer: Transfer) -> bool {
        match transfer {
            Transfer::Put { .. } => {
                locator.bucket == self.managed && locator.staging_upload().is_some()
            }
            Transfer::Get { range } => {
                (locator.bucket == self.managed && locator.is_final_managed())
                    || (locator.bucket == self.exports && range.is_none() && locator.is_portable())
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum Transfer {
    Get { range: Option<ReadRange> },
    Put { bytes: u64, sha256: [u8; 32] },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReadRange {
    start: u64,
    end: u64,
}

impl ReadRange {
    pub fn new(start: u64, end: u64) -> Result<Self, Error> {
        if end
            .checked_sub(start)
            .is_none_or(|diff| diff >= 8 * 1024 * 1024)
        {
            return Err(Error::InvalidTransfer);
        }
        Ok(Self { start, end })
    }

    pub fn start(self) -> u64 {
        self.start
    }
    pub fn end(self) -> u64 {
        self.end
    }

    pub fn header(self) -> String {
        format!("bytes={}-{}", self.start, self.end)
    }

    pub fn content_range(self, total: u64) -> String {
        format!("bytes {}-{}/{total}", self.start, self.end)
    }
}
