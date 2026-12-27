//! Machine-host workspace containment, file/folder hashing, and <= 60s
//! `owner_workspace` envelope signing for `attachment_reference_save` (CL-926).

mod contain;
pub mod dispatch;
mod envelope;
mod error;
pub mod helper;
#[cfg(target_os = "macos")]
pub mod mac_socket;
pub mod wire;

pub use contain::{HashLimits, HashedEntry, workspace_fingerprint};
pub use dispatch::{
    EnrolledWorkspace, HostIdentityExpected, current_unix_secs, finalize_wire_reply,
    parse_host_workspaces, prepare_wire_request,
};
pub use envelope::{
    DEFAULT_PROOF_TTL_SECS, EntryKind, HostIdentity, MAX_PROOF_TTL_SECS, MachineProof,
    ProofAdmission, ProofRequest, ReferenceFile, RelinkTarget, RequestBinding, SAVE_METHOD,
    SignedReferenceSave, WORKSPACE_PURPOSE, WorkspaceTarget, verify_proof_window,
};
pub use error::ProofError;

use checklist_domain::identity::{Attestor, Digest, PublicKey, Signature};
use contain::PinnedRoot;
use envelope::{
    build_envelope, build_unsigned_args, extract_nonce, validate_reference_file, validate_request,
};
use std::path::Path;
use uuid::Uuid;

/// Pin the enrolled workspace root and hash `target` without leaving the root,
/// following symlinks, or reading beyond kernel POSIX DAC permissions.
pub fn hash_workspace_entry(
    workspace_root: &Path,
    target: &Path,
    root_ref: Uuid,
    root_fingerprint: Digest,
    kind: EntryKind,
    limits: HashLimits,
) -> Result<HashedEntry, ProofError> {
    let root = PinnedRoot::open(workspace_root, root_ref, root_fingerprint)?;
    let hashed = root.hash_entry(target, kind, limits)?;
    root.verify()?;
    Ok(hashed)
}

/// Assemble and sign an `owner_workspace` envelope valid for `<= 60s` from an
/// already-hashed workspace entry (used by the root supervisor after its
/// unprivileged helper returns verified metadata).
pub fn sign_hashed_reference_save(
    hashed: HashedEntry,
    req: &ProofRequest,
    attestor: &Attestor,
    now_secs: i64,
) -> Result<SignedReferenceSave, ProofError> {
    let nonce = validate_request(req)?;
    let expires_at = now_secs
        .checked_add(req.admission.ttl_secs)
        .ok_or(ProofError::Expired)?;
    verify_proof_window(now_secs, expires_at)?;

    let local_ref = req.local_ref.unwrap_or_else(Uuid::new_v4);
    let file = ReferenceFile {
        local_ref,
        kind: hashed.kind,
        name: hashed.name,
        size: hashed.size,
        sha256: hashed.sha256,
    };
    validate_reference_file(&file, req.kind)?;

    let unsigned_args = build_unsigned_args(req, &file);
    let envelope = build_envelope(req, nonce, &unsigned_args, expires_at, now_secs)?;
    let raw_sig = attestor
        .sign_envelope(&envelope)
        .map_err(|_| ProofError::Signing)?;
    let signature = Signature::parse(&raw_sig).map_err(|_| ProofError::Signing)?;
    attestor
        .public_key()
        .verify(&envelope, &signature)
        .map_err(|_| ProofError::Signing)?;

    Ok(SignedReferenceSave {
        file,
        machine_proof: MachineProof {
            machine_id: req.host.machine_id.clone(),
            machine_generation: req.host.machine_generation,
            machine_grant_generation: req.host.machine_grant_generation,
            expires_at,
            signature,
        },
        unsigned_args,
    })
}

/// Independently verify a signed `attachment_reference_save` proof against the
/// exact request context, machine public key, and `<= 60s` validity window.
pub fn verify_reference_save(
    signed: &SignedReferenceSave,
    req: &ProofRequest,
    public_key: &PublicKey,
    now_secs: i64,
) -> Result<(), ProofError> {
    let nonce = extract_nonce(&req.admission.token)?;
    validate_request(req)?;
    validate_reference_file(&signed.file, req.kind)?;
    if signed.machine_proof.machine_id != req.host.machine_id
        || signed.machine_proof.machine_generation != req.host.machine_generation
        || signed.machine_proof.machine_grant_generation != req.host.machine_grant_generation
    {
        return Err(ProofError::Signing);
    }
    let expected_args = build_unsigned_args(req, &signed.file);
    if signed.unsigned_args != expected_args {
        return Err(ProofError::Changed);
    }
    let envelope = build_envelope(
        req,
        nonce,
        &signed.unsigned_args,
        signed.machine_proof.expires_at,
        now_secs,
    )?;
    public_key
        .verify(&envelope, &signed.machine_proof.signature)
        .map_err(|_| ProofError::Signing)
}
