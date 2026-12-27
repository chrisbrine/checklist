//! Host wire dispatch: resolves enrolled workspaces exclusively from host-owned
//! configuration, signs `<= 60s` proofs, and refuses any host-path leakage.

use crate::{
    HashLimits, ProofError, ProofRequest, SignedReferenceSave, sign_reference_save,
    verify_reference_save,
    wire::{MAX_WIRE_FRAME_BYTES, WireError, WireSignReply, WireSignRequest},
};
use checklist_domain::identity::{Attestor, Digest};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub struct EnrolledWorkspace {
    pub project_id: Option<String>,
    pub workspace_path: PathBuf,
    pub root_ref: Uuid,
    pub root_fingerprint: Digest,
}

pub struct HostProofContext<'a> {
    pub origin: &'a str,
    pub server_id: Uuid,
    pub incarnation: Uuid,
    pub machine_id: &'a str,
    pub machine_generation: i64,
    pub attestor: &'a Attestor,
    pub workspaces: &'a [EnrolledWorkspace],
    pub now_secs: i64,
    pub limits: HashLimits,
}

pub fn handle_wire_frame(frame: &[u8], ctx: &HostProofContext<'_>) -> WireSignReply {
    match sign_wire_frame(frame, ctx) {
        Ok(signed) => WireSignReply::Ok(Box::new(signed)),
        Err(error) => WireSignReply::Err(WireError::from(error)),
    }
}

pub fn current_unix_secs() -> Result<i64, ProofError> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ProofError::Expired)?
        .as_secs();
    i64::try_from(secs).map_err(|_| ProofError::Expired)
}

fn sign_wire_frame(
    frame: &[u8],
    ctx: &HostProofContext<'_>,
) -> Result<SignedReferenceSave, ProofError> {
    if frame.is_empty() || frame.len() > MAX_WIRE_FRAME_BYTES {
        return Err(ProofError::InvalidRequest("wire frame outside size limit"));
    }
    let wire: WireSignRequest = serde_json::from_slice(frame)
        .map_err(|_| ProofError::InvalidRequest("malformed file proof request"))?;
    let (target_path, req) = wire.into_proof_request();
    check_host_identity(&req, ctx)?;
    let workspace = select_workspace(&req, ctx.workspaces)?;
    let signed = sign_reference_save(
        &workspace.workspace_path,
        Path::new(&target_path),
        &req,
        ctx.attestor,
        ctx.now_secs,
        ctx.limits,
    )?;
    verify_reference_save(&signed, &req, &ctx.attestor.public_key(), ctx.now_secs)?;
    ensure_no_path_in_reply(&signed, &req.workspace.project_id, &workspace.workspace_path)?;
    Ok(signed)
}

fn check_host_identity(req: &ProofRequest, ctx: &HostProofContext<'_>) -> Result<(), ProofError> {
    if req.host.origin != ctx.origin
        || req.host.server_id != ctx.server_id
        || req.host.incarnation != ctx.incarnation
        || req.host.machine_id != ctx.machine_id
        || req.host.machine_generation != ctx.machine_generation
    {
        return Err(ProofError::RootMismatch);
    }
    Ok(())
}

fn select_workspace<'a>(
    req: &ProofRequest,
    workspaces: &'a [EnrolledWorkspace],
) -> Result<&'a EnrolledWorkspace, ProofError> {
    let mut matches = workspaces.iter().filter(|grant| {
        grant.root_ref == req.workspace.root_ref
            && grant.root_fingerprint == req.workspace.root_fingerprint
            && grant
                .project_id
                .as_deref()
                .is_none_or(|project| project == req.workspace.project_id)
    });
    matches
        .next()
        .filter(|_| matches.next().is_none())
        .ok_or(ProofError::RootMismatch)
}

fn ensure_no_path_in_reply(
    signed: &SignedReferenceSave,
    project_id: &str,
    workspace_root: &Path,
) -> Result<(), ProofError> {
    let command = signed.command_args(project_id)?;
    let wire_json = serde_json::to_string(&command).map_err(|_| ProofError::Signing)?;
    if let Some(root_str) = workspace_root.to_str()
        && !root_str.is_empty()
        && wire_json.contains(root_str)
    {
        return Err(ProofError::Signing);
    }
    Ok(())
}
