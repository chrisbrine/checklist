use super::FileScope;
use crate::identity::{Digest, InvalidIdentity, Signature};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const FILE_SCOPE_PROOF_META: &str = "checklist/file-scope-proof";
pub const FILE_SCOPE_PURPOSE: &str = "workspace_file_scopes";
pub const FLEET_WORKSPACE_STORAGE_PREFIX: &str = "fleet-ext4-";

pub fn fleet_workspace_storage(id: &str) -> bool {
    id.strip_prefix(FLEET_WORKSPACE_STORAGE_PREFIX)
        .is_some_and(|tag| {
            tag.len() == 16
                && tag
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

/// The file scope authority confirmed when the service issues a command admission.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileScopeBinding {
    pub session_id: String,
    pub session_generation: i64,
    pub workspace_id: String,
    pub workspace_revision: i64,
    pub root_fingerprint: Digest,
}

/// Canonical coordinates witnessed by the machine host for an enrolled workspace.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileScopeReport {
    pub binding: FileScopeBinding,
    pub root: String,
    pub storage: String,
    pub files: Vec<FileScope>,
}

impl FileScopeReport {
    pub fn payload(&self, arguments: &Map<String, Value>) -> Result<Digest, InvalidIdentity> {
        Digest::canonical(&(self, arguments))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedFileScopes {
    pub report: FileScopeReport,
    pub expires_at: String,
    pub signature: Signature,
}

impl SignedFileScopes {
    pub fn parse(value: &Value) -> Result<Self, serde_json::Error> {
        Self::deserialize(value)
    }
}
