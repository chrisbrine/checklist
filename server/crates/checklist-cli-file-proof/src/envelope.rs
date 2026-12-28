use crate::contain::validate_label;
use crate::error::ProofError;
use checklist_domain::identity::{
    Digest, Envelope, Origin, Signature, decode_secret, identifier_valid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

pub const MAX_PROOF_TTL_SECS: i64 = 60;
pub const DEFAULT_PROOF_TTL_SECS: i64 = 45;
pub const SAVE_METHOD: &str = "attachment_reference_save";
pub const WORKSPACE_PURPOSE: &str = "owner_workspace";
const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
}

impl EntryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelinkTarget {
    pub attachment_id: String,
    pub expected_revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestBinding {
    pub request_id: String,
    pub expected_revision: i64,
    pub form_revision: i64,
    pub file_request_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostIdentity {
    pub origin: String,
    pub server_id: Uuid,
    pub incarnation: Uuid,
    pub authority_epoch: i64,
    pub owner_issuer_id: String,
    pub owner_generation: i64,
    pub machine_id: String,
    pub machine_generation: i64,
    pub machine_grant_generation: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceTarget {
    pub project_id: String,
    pub task_id: String,
    pub expected_ticket_revision: i64,
    pub workspace_revision: i64,
    pub root_ref: Uuid,
    pub root_fingerprint: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofAdmission {
    pub command_id: Uuid,
    pub token: String,
    pub ttl_secs: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofRequest {
    pub host: HostIdentity,
    pub workspace: WorkspaceTarget,
    pub admission: ProofAdmission,
    pub kind: EntryKind,
    pub relink: Option<RelinkTarget>,
    pub request: Option<RequestBinding>,
    pub local_ref: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceFile {
    pub local_ref: Uuid,
    pub kind: EntryKind,
    pub name: String,
    pub size: i64,
    pub sha256: Digest,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineProof {
    pub machine_id: String,
    pub machine_generation: i64,
    pub machine_grant_generation: i64,
    pub expires_at: i64,
    pub signature: Signature,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReferenceSave {
    pub file: ReferenceFile,
    pub machine_proof: MachineProof,
    pub unsigned_args: Value,
}

impl SignedReferenceSave {
    /// Complete JSON body for `POST /v1/commands/attachment_reference_save`.
    pub fn command_args(&self, project_id: &str) -> Result<Value, ProofError> {
        if !identifier_valid(project_id) {
            return Err(ProofError::InvalidRequest("invalid project_id"));
        }
        let mut fields = self
            .unsigned_args
            .as_object()
            .cloned()
            .ok_or(ProofError::InvalidRequest("unsigned args must be object"))?;
        fields.insert("project_id".into(), json!(project_id));
        fields.insert(
            "machine_proof".into(),
            serde_json::to_value(&self.machine_proof).map_err(|_| ProofError::Signing)?,
        );
        Ok(Value::Object(fields))
    }
}

pub(crate) fn validate_request(req: &ProofRequest) -> Result<&str, ProofError> {
    Origin::parse(&req.host.origin).map_err(|_| ProofError::InvalidRequest("invalid origin"))?;
    validate_ids(req)?;
    validate_revisions(req)?;
    validate_optional_bindings(req)?;
    if !(1..=MAX_PROOF_TTL_SECS).contains(&req.admission.ttl_secs) {
        return Err(ProofError::Expired);
    }
    extract_nonce(&req.admission.token)
}

fn validate_ids(req: &ProofRequest) -> Result<(), ProofError> {
    let uuids_ok = !req.host.server_id.is_nil()
        && !req.host.incarnation.is_nil()
        && !req.workspace.root_ref.is_nil()
        && !req.admission.command_id.is_nil()
        && req.local_ref.is_none_or(|id| !id.is_nil());
    let idents_ok = identifier_valid(&req.workspace.project_id)
        && identifier_valid(&req.workspace.task_id)
        && identifier_valid(&req.host.owner_issuer_id)
        && identifier_valid(&req.host.machine_id);
    if !uuids_ok || !idents_ok {
        return Err(ProofError::InvalidRequest("invalid proof identifiers"));
    }
    Ok(())
}

fn validate_revisions(req: &ProofRequest) -> Result<(), ProofError> {
    let values = [
        req.host.authority_epoch,
        req.workspace.expected_ticket_revision,
        req.workspace.workspace_revision,
        req.host.owner_generation,
        req.host.machine_generation,
        req.host.machine_grant_generation,
    ];
    if values.iter().any(|&v| !(1..=MAX_SAFE_INT).contains(&v)) {
        return Err(ProofError::InvalidRequest("invalid revision or generation"));
    }
    Ok(())
}

fn validate_optional_bindings(req: &ProofRequest) -> Result<(), ProofError> {
    if let Some(relink) = &req.relink
        && (!identifier_valid(&relink.attachment_id)
            || !(1..=MAX_SAFE_INT).contains(&relink.expected_revision))
    {
        return Err(ProofError::InvalidRequest("invalid relink target"));
    }
    match &req.request {
        Some(binding) => {
            if !identifier_valid(&binding.request_id)
                || !identifier_valid(&binding.file_request_id)
                || !(1..=MAX_SAFE_INT).contains(&binding.expected_revision)
                || !(1..=MAX_SAFE_INT).contains(&binding.form_revision)
            {
                return Err(ProofError::InvalidRequest("invalid request binding"));
            }
        }
        None if req.kind == EntryKind::Directory => {
            return Err(ProofError::InvalidRequest(
                "directory references require a request binding",
            ));
        }
        None => {}
    }
    Ok(())
}

pub(crate) fn validate_reference_file(
    file: &ReferenceFile,
    kind: EntryKind,
) -> Result<(), ProofError> {
    if file.local_ref.is_nil() || file.kind != kind || !(0..=MAX_SAFE_INT).contains(&file.size) {
        return Err(ProofError::InvalidRequest("invalid reference file"));
    }
    validate_label(&file.name)
}

pub(crate) fn extract_nonce(admission: &str) -> Result<&str, ProofError> {
    let nonce = admission
        .strip_prefix("v1.")
        .ok_or(ProofError::InvalidRequest("invalid admission prefix"))?;
    decode_secret::<32>(nonce)
        .map_err(|_| ProofError::InvalidRequest("invalid admission nonce"))?;
    Ok(nonce)
}

pub fn verify_proof_window(now_secs: i64, expires_at: i64) -> Result<(), ProofError> {
    let remaining = expires_at
        .checked_sub(now_secs)
        .ok_or(ProofError::Expired)?;
    if !(1..=MAX_PROOF_TTL_SECS).contains(&remaining) {
        return Err(ProofError::Expired);
    }
    Ok(())
}

pub(crate) fn build_unsigned_args(req: &ProofRequest, file: &ReferenceFile) -> Value {
    let mut map = Map::new();
    map.insert("task_id".into(), json!(req.workspace.task_id));
    map.insert(
        "expected_ticket_revision".into(),
        json!(req.workspace.expected_ticket_revision),
    );
    map.insert(
        "workspace_revision".into(),
        json!(req.workspace.workspace_revision),
    );
    if let Some(relink) = &req.relink {
        map.insert("attachment_id".into(), json!(relink.attachment_id));
        map.insert("expected_revision".into(), json!(relink.expected_revision));
    }
    map.insert(
        "file".into(),
        json!({
            "local_ref": file.local_ref,
            "kind": file.kind.as_str(),
            "name": file.name,
            "size": file.size,
            "sha256": file.sha256,
        }),
    );
    if let Some(request) = &req.request {
        map.insert(
            "request".into(),
            json!({
                "request_id": request.request_id,
                "expected_revision": request.expected_revision,
                "form_revision": request.form_revision,
                "file_request_id": request.file_request_id,
            }),
        );
    }
    Value::Object(map)
}

pub(crate) fn build_envelope(
    req: &ProofRequest,
    nonce: &str,
    unsigned_args: &Value,
    expires_at: i64,
    now_secs: i64,
) -> Result<Envelope, ProofError> {
    verify_proof_window(now_secs, expires_at)?;
    let payload_sha256 = Digest::canonical(&(
        "checklist-owner-workspace-v1",
        &req.host.owner_issuer_id,
        req.host.owner_generation,
        req.host.authority_epoch,
        req.host.machine_grant_generation,
        req.workspace.root_fingerprint,
        unsigned_args,
    ))
    .map_err(|_| ProofError::Signing)?;
    Ok(Envelope {
        v: 1,
        purpose: WORKSPACE_PURPOSE.into(),
        server_id: req.host.server_id,
        incarnation: req.host.incarnation,
        origin: req.host.origin.clone(),
        issuer_id: req.host.machine_id.clone(),
        issuer_generation: req.host.machine_generation.to_string(),
        challenge_id: req.admission.command_id,
        challenge_nonce: nonce.to_owned(),
        expires_at: expires_at.to_string(),
        method: SAVE_METHOD.into(),
        project_id: Some(req.workspace.project_id.clone()),
        command_id: req.admission.command_id,
        payload_sha256,
    })
}
