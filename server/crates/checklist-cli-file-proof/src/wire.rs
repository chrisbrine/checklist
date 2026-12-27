use crate::envelope::{
    DEFAULT_PROOF_TTL_SECS, EntryKind, HostIdentity, ProofAdmission, ProofRequest, RelinkTarget,
    RequestBinding, SignedReferenceSave, WorkspaceTarget,
};
use crate::error::ProofError;
use checklist_domain::identity::Digest;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Upper bound on one framed local file-proof request or reply on the Mac socket.
pub const MAX_WIRE_FRAME_BYTES: usize = 64 * 1024;

/// Bounded local IPC request from the signed desktop app to the machine host.
/// The workspace root is NEVER supplied here; the host selects it from root-owned config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireSignRequest {
    pub origin: String,
    pub server_id: Uuid,
    pub incarnation: Uuid,
    pub authority_epoch: i64,
    pub project_id: String,
    pub task_id: String,
    pub expected_ticket_revision: i64,
    pub workspace_revision: i64,
    pub root_ref: Uuid,
    pub root_fingerprint: Digest,
    pub owner_issuer_id: String,
    pub owner_generation: i64,
    pub machine_id: String,
    pub machine_generation: i64,
    pub machine_grant_generation: i64,
    pub command_id: Uuid,
    pub admission: String,
    #[serde(default = "default_ttl")]
    pub ttl_secs: i64,
    pub kind: EntryKind,
    pub target_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relink: Option<RelinkTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_ref: Option<Uuid>,
}

const fn default_ttl() -> i64 {
    DEFAULT_PROOF_TTL_SECS
}

impl WireSignRequest {
    pub fn into_proof_request(self) -> (String, ProofRequest) {
        let host = HostIdentity {
            origin: self.origin,
            server_id: self.server_id,
            incarnation: self.incarnation,
            authority_epoch: self.authority_epoch,
            owner_issuer_id: self.owner_issuer_id,
            owner_generation: self.owner_generation,
            machine_id: self.machine_id,
            machine_generation: self.machine_generation,
            machine_grant_generation: self.machine_grant_generation,
        };
        let workspace = WorkspaceTarget {
            project_id: self.project_id,
            task_id: self.task_id,
            expected_ticket_revision: self.expected_ticket_revision,
            workspace_revision: self.workspace_revision,
            root_ref: self.root_ref,
            root_fingerprint: self.root_fingerprint,
        };
        let admission = ProofAdmission {
            command_id: self.command_id,
            token: self.admission,
            ttl_secs: self.ttl_secs,
        };
        let request = ProofRequest {
            host,
            workspace,
            admission,
            kind: self.kind,
            relink: self.relink,
            request: self.request,
            local_ref: self.local_ref,
        };
        (self.target_path, request)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireError {
    pub code: String,
    pub message: String,
}

impl From<ProofError> for WireError {
    fn from(error: ProofError) -> Self {
        Self {
            code: error.code().to_owned(),
            message: error.message().to_owned(),
        }
    }
}

/// Path-free wire reply back to the signed desktop app.
#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireSignReply {
    Ok(Box<SignedReferenceSave>),
    Err(WireError),
}
