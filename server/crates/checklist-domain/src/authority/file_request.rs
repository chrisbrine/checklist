use super::Access;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FILE_SCOPE_LIMIT: usize = 200;
pub const PATH_BYTE_LIMIT: usize = 4096;

/// The exact prepared batch whose claimant needs paths for host attestation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BatchClaimScope {
    pub project_id: String,
    pub batch_id: String,
}

/// Offered handoff or delegation whose recipient needs paths for host attestation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferClaimScope {
    Handoff { project_id: String, target_id: String },
    Delegation { project_id: String, target_id: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileScopeLookup {
    Batch(BatchClaimScope),
    Transfer(TransferClaimScope),
}

/// A requested path and permission, before the machine host resolves containment.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestedFile {
    pub path: String,
    pub access: Access,
}

impl RequestedFile {
    pub fn parse_list(input: &Value) -> Result<Vec<Self>, &'static str> {
        let paths = input.as_array().ok_or("INVALID_INPUT")?;
        if paths.len() > FILE_SCOPE_LIMIT {
            return Err("INVALID_INPUT");
        }
        paths.iter().map(Self::parse).collect()
    }

    fn parse(value: &Value) -> Result<Self, &'static str> {
        let path = value["path"].as_str().ok_or("INVALID_INPUT")?;
        if path.is_empty() || path.len() > PATH_BYTE_LIMIT || path.contains('\0') {
            return Err("INVALID_INPUT");
        }
        Self::deserialize(value).map_err(|_| "INVALID_INPUT")
    }
}
