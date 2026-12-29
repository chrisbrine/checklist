use super::Error;
use checklist_store_media_inspection::s3_key;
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
        if !s3_key::valid_locator(bucket, key) {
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
        s3_key::staging_upload_segment(&self.key).and_then(|id| Uuid::parse_str(id).ok())
    }

    pub fn is_final_managed(&self) -> bool {
        s3_key::is_final_managed_key(&self.key)
    }

    pub(super) fn is_import_blob(&self) -> bool {
        s3_key::is_import_blob_key(&self.key)
    }

    pub fn encoded_copy_source(&self) -> String {
        s3_key::encoded_copy_source(&self.bucket, &self.key)
    }

    pub fn route_matches(&self, request_path: &str) -> bool {
        s3_key::route_matches(&self.bucket, &self.key, request_path)
    }
}

#[derive(Clone)]
pub struct BucketNames {
    managed: String,
    exports: String,
}

impl BucketNames {
    pub fn new(managed: &str, exports: &str) -> Result<Self, Error> {
        if !s3_key::valid_bucket_alias(managed)
            || !s3_key::valid_bucket_alias(exports)
            || managed == exports
        {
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
        let (is_put, has_range) = match transfer {
            Transfer::Put { .. } => (true, false),
            Transfer::Get { range } => (false, range.is_some()),
        };
        s3_key::bucket_allows(
            &self.managed,
            &self.exports,
            &locator.bucket,
            &locator.key,
            is_put,
            has_range,
        )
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
        if !s3_key::valid_read_range(start, end) {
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
        s3_key::range_header(self.start, self.end)
    }

    pub fn content_range(self, total: u64) -> String {
        s3_key::content_range_header(self.start, self.end, total)
    }
}
