//! Closed private wire types for browser-managed reads.

use serde::{Deserialize, Serialize};
#[cfg(feature = "browser-media-wire")]
use std::collections::BTreeMap;
#[cfg(feature = "browser-media-wire")]
use uuid::Uuid;

pub const RESOLVE: &str = "/v1/web/media/resolve";
pub const AUTHORITY: &str = "/v1/web/media/authority";
pub const RELEASE: &str = "/v1/web/media/release";
pub const ICON_LEASE: &str = "/v1/projects/{project_id}/icon/lease";
pub const ATTACHMENT: &str = "/v1/commands/attachment_read";
pub const ORIGINAL: &str = "/v1/commands/media_original_read";
pub const RELEASE_SECRET: &str = "x-checklist-release-secret";
pub const MAX_WHOLE: u64 = 500 * 1024 * 1024;
pub const MAX_ICON: u64 = 5 * 1024 * 1024;
pub const MAX_RANGE: u64 = 8 * 1024 * 1024;
pub const FORMAT_BYTES: usize = 64;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Representation {
    Preview,
    Original,
    Icon,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Selector {
    Attachment {
        project_id: String,
        ticket_id: String,
        attachment_id: String,
        representation: Representation,
        object_version: i64,
        sha256: String,
    },
    MediaOriginal {
        project_id: String,
        round_id: String,
        item_id: String,
        target_id: String,
        reference_id: String,
        object_version: i64,
        sha256: String,
    },
    ProjectIcon {
        project_id: String,
        object_id: String,
        object_version: i64,
        sha256: String,
    },
}

impl Selector {
    pub fn exact(&self) -> (&str, i64, &str) {
        match self {
            Self::Attachment {
                project_id,
                object_version,
                sha256,
                ..
            }
            | Self::MediaOriginal {
                project_id,
                object_version,
                sha256,
                ..
            }
            | Self::ProjectIcon {
                project_id,
                object_version,
                sha256,
                ..
            } => (project_id, *object_version, sha256),
        }
    }

    pub fn compatible(&self, actual: Representation) -> bool {
        use Representation::*;
        match self {
            Self::Attachment {
                representation: Preview,
                ..
            } => matches!(actual, Preview | Original),
            Self::Attachment {
                representation: Original,
                ..
            }
            | Self::MediaOriginal { .. } => actual == Original,
            Self::ProjectIcon { .. } => actual == Icon,
            _ => false,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Resolved {
    pub size: u64,
    pub content_type: String,
    pub representation: Representation,
    pub filename: String,
}

#[cfg(feature = "browser-media-wire")]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Transfer {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub expires_at: String,
}

#[cfg(feature = "browser-media-wire")]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub selector: Selector,
    pub object_id: Uuid,
    pub grant_id: Uuid,
    pub object_version: i64,
    pub size: u64,
    pub representation: Representation,
    pub content_type: String,
    pub sha256: String,
    pub offset: u64,
    pub length: u64,
    pub eof: bool,
    pub chunk_sha256: Option<String>,
    pub format_prefix: Option<Vec<u8>>,
    pub hold_id: String,
    pub expires_at: String,
    pub transfer: Transfer,
    pub release_secret: String,
}

#[cfg(feature = "browser-media-wire")]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Authority {
    pub project_id: String,
    pub hold_id: String,
    pub grant_id: Uuid,
    pub object_id: Uuid,
    pub object_version: i64,
    pub sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub issuer_id: String,
    pub project_id: String,
    pub hold_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Closed {
    pub admissions_closed: bool,
    pub retention_active: bool,
}

pub fn sha256_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
