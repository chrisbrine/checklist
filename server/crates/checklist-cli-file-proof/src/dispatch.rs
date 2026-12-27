//! Host wire dispatch: resolves enrolled workspaces exclusively from host-owned
//! configuration with strict project isolation and multi-provider deduplication,
//! signs `<= 60s` proofs, and refuses any host-path leakage.

use crate::{
    HashedEntry, ProofError, ProofRequest, SignedReferenceSave,
    envelope::validate_request,
    sign_hashed_reference_save, verify_reference_save,
    wire::{MAX_WIRE_FRAME_BYTES, WireSignRequest},
};
use checklist_domain::identity::{Attestor, Digest, identifier_valid};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrolledWorkspace {
    pub project_id: String,
    pub workspace_path: PathBuf,
    pub root_ref: Uuid,
    pub root_fingerprint: Digest,
}

pub struct HostIdentityExpected<'a> {
    pub origin: &'a str,
    pub server_id: Uuid,
    pub incarnation: Uuid,
    pub machine_id: &'a str,
    pub machine_generation: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHostConfig {
    pub origin: String,
    pub server_id: Uuid,
    pub incarnation: Uuid,
    pub pairing_account: (u32, u32),
}

#[derive(Deserialize)]
struct HostInstallation {
    server_id: Uuid,
    incarnation: Uuid,
}

#[derive(Deserialize)]
struct HostConfigView {
    origin: String,
    installation: HostInstallation,
    project_id: Option<String>,
    #[serde(default)]
    grants: Vec<HostGrantView>,
}

#[derive(Deserialize)]
struct HostGrantView {
    uid: u32,
    gid: u32,
    #[serde(default)]
    project_id: Option<String>,
    workspace_path: PathBuf,
    root_ref: String,
    root_fingerprint: Digest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerWorkspaceEntry {
    uid: u32,
    gid: u32,
    project_id: String,
    workspace_path: PathBuf,
    root_ref: Uuid,
    root_fingerprint: Digest,
}

pub fn current_unix_secs() -> Result<i64, ProofError> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ProofError::Expired)?
        .as_secs();
    i64::try_from(secs).map_err(|_| ProofError::Expired)
}

fn decode_host_config(
    config_json: &[u8],
    expected_origin: &str,
) -> Result<HostConfigView, ProofError> {
    let config: HostConfigView =
        serde_json::from_slice(config_json).map_err(|_| ProofError::RootMismatch)?;
    if config.origin != expected_origin
        || config.installation.server_id.is_nil()
        || config.installation.incarnation.is_nil()
    {
        return Err(ProofError::RootMismatch);
    }
    Ok(config)
}

pub fn parse_host_config(
    config_json: &[u8],
    expected_origin: &str,
) -> Result<ParsedHostConfig, ProofError> {
    let config = decode_host_config(config_json, expected_origin)?;
    let first = config
        .grants
        .first()
        .map(|g| (g.uid, g.gid))
        .filter(|&(uid, gid)| uid != 0 && gid != 0)
        .ok_or(ProofError::RootMismatch)?;
    if !config.grants.iter().all(|g| (g.uid, g.gid) == first) {
        return Err(ProofError::RootMismatch);
    }
    Ok(ParsedHostConfig {
        origin: config.origin,
        server_id: config.installation.server_id,
        incarnation: config.installation.incarnation,
        pairing_account: first,
    })
}

/// Parse host-owned `owner-workspaces.json` and `config.json` grants for one account,
/// requiring an explicit `project_id` on every workspace entry (never wildcarding `None`),
/// normalizing both UUID and `mac-<40hex>-<uuid>` root references, and deduplicating
/// identical multi-provider tuples while preserving conflicting paths so `select_workspace`
/// refuses ambiguity.
pub fn parse_host_workspaces(
    owner_json: Option<&[u8]>,
    config_json: &[u8],
    expected_origin: &str,
    account: (u32, u32),
) -> Result<Vec<EnrolledWorkspace>, ProofError> {
    let config = decode_host_config(config_json, expected_origin)?;
    let mut result = Vec::new();
    if let Some(bytes) = owner_json {
        append_owner_workspaces(bytes, account, &mut result)?;
    }
    append_config_grants(&config, account, &mut result);
    Ok(result)
}

fn append_owner_workspaces(
    bytes: &[u8],
    account: (u32, u32),
    out: &mut Vec<EnrolledWorkspace>,
) -> Result<(), ProofError> {
    let entries: Vec<OwnerWorkspaceEntry> =
        serde_json::from_slice(bytes).map_err(|_| ProofError::RootMismatch)?;
    for entry in entries {
        if (entry.uid, entry.gid) != account {
            continue;
        }
        if !identifier_valid(&entry.project_id) || entry.root_ref.is_nil() {
            return Err(ProofError::RootMismatch);
        }
        push_dedup(
            out,
            EnrolledWorkspace {
                project_id: entry.project_id,
                workspace_path: entry.workspace_path,
                root_ref: entry.root_ref,
                root_fingerprint: entry.root_fingerprint,
            },
        );
    }
    Ok(())
}

fn append_config_grants(
    config: &HostConfigView,
    account: (u32, u32),
    out: &mut Vec<EnrolledWorkspace>,
) {
    for grant in &config.grants {
        if (grant.uid, grant.gid) != account {
            continue;
        }
        let Some(project_id) = grant.project_id.as_deref().or(config.project_id.as_deref()) else {
            continue;
        };
        let Some(root_ref) = parse_grant_root_ref(&grant.root_ref) else {
            continue;
        };
        if !identifier_valid(project_id) || root_ref.is_nil() {
            continue;
        }
        push_dedup(
            out,
            EnrolledWorkspace {
                project_id: project_id.to_owned(),
                workspace_path: grant.workspace_path.clone(),
                root_ref,
                root_fingerprint: grant.root_fingerprint,
            },
        );
    }
}

fn push_dedup(out: &mut Vec<EnrolledWorkspace>, candidate: EnrolledWorkspace) {
    if !out.contains(&candidate) {
        out.push(candidate);
    }
}

fn parse_grant_root_ref(raw: &str) -> Option<Uuid> {
    if let Ok(uuid) = Uuid::parse_str(raw) {
        return Some(uuid);
    }
    let rest = raw.strip_prefix("mac-")?;
    if rest.len() > 41
        && rest.as_bytes()[40] == b'-'
        && rest[..40]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Uuid::parse_str(&rest[41..]).ok();
    }
    None
}

pub fn prepare_wire_request<'a>(
    frame: &[u8],
    expected: &HostIdentityExpected<'_>,
    workspaces: &'a [EnrolledWorkspace],
) -> Result<(String, ProofRequest, &'a EnrolledWorkspace), ProofError> {
    if frame.is_empty() || frame.len() > MAX_WIRE_FRAME_BYTES {
        return Err(ProofError::InvalidRequest("wire frame outside size limit"));
    }
    let wire: WireSignRequest = serde_json::from_slice(frame)
        .map_err(|_| ProofError::InvalidRequest("malformed file proof request"))?;
    let (target_path, req) = wire.into_proof_request();
    validate_request(&req)?;
    check_host_identity(&req, expected)?;
    let workspace = select_workspace(&req, workspaces)?;
    Ok((target_path, req, workspace))
}

pub fn finalize_wire_reply(
    hashed: HashedEntry,
    req: &ProofRequest,
    workspace_path: &Path,
    attestor: &Attestor,
    now_secs: i64,
) -> Result<SignedReferenceSave, ProofError> {
    let signed = sign_hashed_reference_save(hashed, req, attestor, now_secs)?;
    verify_reference_save(&signed, req, &attestor.public_key(), now_secs)?;
    ensure_no_path_in_reply(&signed, &req.workspace.project_id, workspace_path)?;
    Ok(signed)
}

fn check_host_identity(
    req: &ProofRequest,
    expected: &HostIdentityExpected<'_>,
) -> Result<(), ProofError> {
    if req.host.origin != expected.origin
        || req.host.server_id != expected.server_id
        || req.host.incarnation != expected.incarnation
        || req.host.machine_id != expected.machine_id
        || req.host.machine_generation != expected.machine_generation
    {
        return Err(ProofError::RootMismatch);
    }
    Ok(())
}

fn select_workspace<'a>(
    req: &ProofRequest,
    workspaces: &'a [EnrolledWorkspace],
) -> Result<&'a EnrolledWorkspace, ProofError> {
    let mut chosen: Option<&'a EnrolledWorkspace> = None;
    for grant in workspaces {
        if grant.project_id != req.workspace.project_id
            || grant.root_ref != req.workspace.root_ref
            || grant.root_fingerprint != req.workspace.root_fingerprint
        {
            continue;
        }
        match chosen {
            None => chosen = Some(grant),
            Some(existing) if existing.workspace_path == grant.workspace_path => {}
            Some(_) => return Err(ProofError::RootMismatch),
        }
    }
    chosen.ok_or(ProofError::RootMismatch)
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
