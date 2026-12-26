//! Seed configuration types for `FakeIssueSource`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::model::{ExternalItem, ExternalScope};
use crate::source::ValidatedAccount;
use crate::time_serde;

/// Configured response for one credential secret in `FakeIssueSource`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FakeCredentialBehavior {
    Valid {
        account: ValidatedAccount,
    },
    Rejected {
        message: String,
    },
    Expired {
        #[serde(default, with = "time_serde::option")]
        expired_at: Option<OffsetDateTime>,
        message: String,
    },
    PermissionMissing {
        missing_permissions: Vec<String>,
        message: String,
    },
    ApprovalPending {
        message: String,
    },
    InstallationMissing {
        #[serde(default)]
        install_url: Option<String>,
        message: String,
    },
    VaultUnavailable {
        message: String,
    },
}

/// Configured response for one attachment URL in `FakeIssueSource`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FakeAttachmentBehavior {
    Bytes { data: Vec<u8> },
    AccessDenied { message: String },
    HostDisallowed { host: String },
}

/// One stored item record inside `FakeIssueSource`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FakeItemRecord {
    pub item: ExternalItem,
    #[serde(default)]
    pub is_pull_request: bool,
    #[serde(default)]
    pub deleted_or_transferred: bool,
}

/// Declarative seed configuration for `FakeIssueSource`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FakeSourceConfig {
    #[serde(default)]
    pub credentials: BTreeMap<String, FakeCredentialBehavior>,
    #[serde(default)]
    pub scopes: Vec<ExternalScope>,
    #[serde(default)]
    pub items: BTreeMap<String, Vec<FakeItemRecord>>,
    #[serde(default)]
    pub attachments: BTreeMap<String, FakeAttachmentBehavior>,
    #[serde(default)]
    pub scope_etags: BTreeMap<String, String>,
    #[serde(default)]
    pub rate_limited_scopes: BTreeMap<String, String>,
    #[serde(default)]
    pub webhook_secret: Option<String>,
    #[serde(default)]
    pub use_bracketed_marker: bool,
}
