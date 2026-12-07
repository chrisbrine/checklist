use super::{Digest, Envelope, InvalidIdentity, decode_secret, encode_secret};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

mod host;
pub use host::{MachineHost, MachinePlatform};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    Owner,
    Agent,
    Machine,
}

impl Audience {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
            Self::Machine => "machine",
        }
    }

    pub fn issuer_kind(self) -> &'static str {
        match self {
            Self::Owner => "owner_device",
            Self::Agent => "agent_session",
            Self::Machine => "machine",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyPurpose {
    OwnerSigning,
    OwnerTransport,
    MachineAttestation,
}

impl KeyPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OwnerSigning => "owner_signing",
            Self::OwnerTransport => "owner_transport",
            Self::MachineAttestation => "machine_attestation",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentPurpose {
    FirstOwner,
    AdditionalOwner,
    OwnerKeyRotation,
    MachineEnroll,
    MachineKeyRotation,
}

impl EnrollmentPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FirstOwner => "first_owner",
            Self::AdditionalOwner => "additional_owner",
            Self::OwnerKeyRotation => "owner_key_rotation",
            Self::MachineEnroll => "machine_enroll",
            Self::MachineKeyRotation => "machine_key_rotation",
        }
    }

    pub fn audience(self) -> Audience {
        match self {
            Self::FirstOwner | Self::AdditionalOwner | Self::OwnerKeyRotation => Audience::Owner,
            Self::MachineEnroll | Self::MachineKeyRotation => Audience::Machine,
        }
    }

    pub fn successor(self) -> bool {
        matches!(self, Self::OwnerKeyRotation | Self::MachineKeyRotation)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentTarget {
    pub issuer_id: String,
    pub fingerprint: Digest,
    pub purpose: KeyPurpose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
}

impl EnrollmentTarget {
    pub fn validate(&self, purpose: EnrollmentPurpose) -> Result<(), InvalidIdentity> {
        let valid_purpose = match purpose {
            EnrollmentPurpose::FirstOwner | EnrollmentPurpose::AdditionalOwner => {
                self.purpose == KeyPurpose::OwnerSigning
            }
            EnrollmentPurpose::OwnerKeyRotation => {
                matches!(
                    self.purpose,
                    KeyPurpose::OwnerSigning | KeyPurpose::OwnerTransport
                )
            }
            EnrollmentPurpose::MachineEnroll | EnrollmentPurpose::MachineKeyRotation => {
                self.purpose == KeyPurpose::MachineAttestation
            }
        };
        if !valid_purpose
            || !identifier_valid(&self.issuer_id)
            || self.generation.is_some() != purpose.successor()
        {
            return Err(InvalidIdentity);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Read,
    Write,
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceApproval {
    pub id: String,
    pub project_id: String,
    pub root_ref: String,
    pub root_fingerprint: Digest,
    pub binding_scope: String,
    pub permission: Permission,
    #[serde(deserialize_with = "unique_capabilities")]
    pub capabilities: BTreeSet<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachineApproval {
    pub providers: BTreeSet<String>,
    pub workspaces: Vec<WorkspaceApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<MachineHost>,
}

impl MachineApproval {
    pub fn validate(&self) -> Result<(), InvalidIdentity> {
        if let Some(host) = &self.host {
            host.validate()?;
        }
        if self.providers.is_empty()
            || self.providers.len() > 16
            || !self.providers.iter().all(|name| capability_valid(name))
            || self.workspaces.len() > 32
        {
            return Err(InvalidIdentity);
        }
        let mut ids = BTreeSet::new();
        let mut roots = BTreeSet::new();
        for workspace in &self.workspaces {
            if ![
                &workspace.id,
                &workspace.project_id,
                &workspace.root_ref,
                &workspace.binding_scope,
            ]
            .into_iter()
            .all(|it| identifier_valid(it))
                || !ids.insert(&workspace.id)
                || !roots.insert(&workspace.root_ref)
                || !capabilities_valid(&workspace.capabilities)
            {
                return Err(InvalidIdentity);
            }
        }
        Ok(())
    }
}

/// The trusted host signs all these fields. An unverified binding derives no authority.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrokerBinding {
    pub provider: String,
    pub native_installation: String,
    pub conversation: String,
    pub subagent: Option<String>,
    pub parent_session: Option<String>,
    pub workspace_id: String,
    pub root_ref: String,
    pub root_fingerprint: Digest,
    pub binding_scope: String,
    pub roles: BTreeSet<String>,
    #[serde(deserialize_with = "unique_capabilities")]
    pub capabilities: BTreeSet<String>,
}

impl BrokerBinding {
    /// The protected Claude worker owns the session across shim reconnects.
    pub fn claude_desktop_worker_generation(
        installation: &str,
        pid: u32,
        (uid, gid): (u32, u32),
        started: (u64, u64),
        pid_version: Option<u32>,
    ) -> Result<Uuid, InvalidIdentity> {
        if !identifier_valid(installation)
            || pid <= 1
            || uid == 0
            || gid == 0
            || started.0 == 0
            || started.1 >= 1_000_000
        {
            return Err(InvalidIdentity);
        }
        let legacy = (
            "checklist-claude-desktop-worker-v1",
            installation,
            pid,
            uid,
            gid,
            started,
        );
        let digest = match pid_version {
            Some(version) => {
                Digest::canonical(&("checklist-claude-desktop-worker-v2", legacy, version))?
            }
            None => Digest::canonical(&legacy)?,
        };
        let bytes = digest.as_bytes()[..16]
            .try_into()
            .expect("fixed digest prefix");
        Ok(uuid::Builder::from_custom_bytes(bytes).into_uuid())
    }

    pub fn validate(&self) -> Result<(), InvalidIdentity> {
        if ![
            self.native_installation.as_str(),
            self.conversation.as_str(),
            self.workspace_id.as_str(),
            self.root_ref.as_str(),
            self.binding_scope.as_str(),
        ]
        .into_iter()
        .chain(self.subagent.as_deref())
        .chain(self.parent_session.as_deref())
        .all(identifier_valid)
            || !capability_valid(&self.provider)
            || self.subagent.is_some() != self.parent_session.is_some()
            || self.roles.is_empty()
            || !self
                .roles
                .iter()
                .all(|role| matches!(role.as_str(), "worker" | "reviewer" | "orchestrator"))
            || !capabilities_valid(&self.capabilities)
        {
            return Err(InvalidIdentity);
        }
        Ok(())
    }

    pub fn validate_conversation_proof(
        &self,
        target: &ConversationProofTarget,
    ) -> Result<(), InvalidIdentity> {
        if !self.proof_target_matches(target)
            || self.subagent.is_some()
            || target.worker_generation.get_version() != Some(uuid::Version::Custom)
            || target.delivery_attempt.is_nil()
            || target.reported_uuid.is_some_and(|id| id.is_nil())
        {
            return Err(InvalidIdentity);
        }
        if let Some(location) = &target.signed_location {
            location.validate(self)?;
        }
        Ok(())
    }

    fn proof_target_matches(&self, target: &ConversationProofTarget) -> bool {
        match (self.provider.as_str(), self.binding_scope.as_str()) {
            ("claude", "claude_desktop") => {
                self.conversation == target.worker_generation.to_string()
                    && (target.signed_location.is_none() || target.reported_uuid.is_some())
            }
            ("codex", "codex_desktop") => {
                Uuid::parse_str(&self.conversation)
                    .is_ok_and(|id| !id.is_nil() && id.to_string() == self.conversation)
                    && target.signed_location.is_some()
                    && target.reported_uuid.is_none()
            }
            _ => false,
        }
    }

    pub fn conversation_proof_binding(&self) -> Option<&'static str> {
        match (self.provider.as_str(), self.binding_scope.as_str()) {
            ("codex", "codex_desktop") => Some("host_thread_meta"),
            ("claude", "claude_desktop") => Some("exclusive_stdio"),
            _ => None,
        }
    }

    /// Extend the ordinary grant-bound enrollment digest with a closed native target.
    pub fn conversation_proof_digest(
        &self,
        enrollment: Digest,
        target: &ConversationProofTarget,
    ) -> Result<Digest, InvalidIdentity> {
        self.validate_conversation_proof(target)?;
        Digest::canonical(&json!({"enrollment":enrollment,"conversation_proof":target}))
    }
}

mod conversation;
pub use conversation::{
    ConversationProofTarget, SealedConversationChallenge, SignedConversationLocation,
};

impl Envelope {
    /// The machine picks a fresh opening key and sends it only over trusted HTTPS.
    /// The response returns the envelope with an empty nonce until the broker opens it.
    pub fn seal_conversation_proof(
        &mut self,
        opening_key: &[u8; 32],
    ) -> Result<String, InvalidIdentity> {
        let mut proof = decode_secret::<32>(&self.challenge_nonce)?.to_vec();
        self.challenge_nonce.clear();
        let mut iv = [0; 12];
        SystemRandom::new()
            .fill(&mut iv)
            .map_err(|_| InvalidIdentity)?;
        let key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, opening_key)
            .map_err(|_| InvalidIdentity)?;
        aead::LessSafeKey::new(key)
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(iv),
                aead::Aad::from(self.message()?),
                &mut proof,
            )
            .map_err(|_| InvalidIdentity)?;
        Ok(encode_secret(&[iv.as_slice(), &proof].concat()))
    }
    /// Open a sealed nonce on the original envelope after the pinned return.
    pub fn open_conversation_proof(
        &mut self,
        opening_key: &[u8; 32],
        sealed: &str,
    ) -> Result<(), InvalidIdentity> {
        if !self.challenge_nonce.is_empty() {
            return Err(InvalidIdentity);
        }
        let mut proof = decode_secret::<60>(sealed)?;
        let (iv, ciphertext) = proof.split_at_mut(12);
        let iv = iv.try_into().map_err(|_| InvalidIdentity)?;
        let key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, opening_key)
            .map_err(|_| InvalidIdentity)?;
        let nonce = aead::LessSafeKey::new(key)
            .open_in_place(
                aead::Nonce::assume_unique_for_key(iv),
                aead::Aad::from(self.message()?),
                ciphertext,
            )
            .map_err(|_| InvalidIdentity)?;
        self.challenge_nonce = encode_secret(nonce);
        Ok(())
    }
}

pub const PROJECT_SETUP: &str = "agent_project_setup";
pub const PROJECT_SETUP_METHOD: &str = "POST /v1/auth/agents/enroll";

/// The machine supervisor supplies the actual native directory, separately
/// from the untrusted arguments of the model's first command.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSetup {
    pub binding: BrokerBinding,
    pub workspace_path: String,
}

impl WorkspaceSetup {
    pub fn validate(&self) -> Result<(), InvalidIdentity> {
        use std::path::{Component, Path, PathBuf};
        self.binding.validate()?;
        let binding = &self.binding;
        let path = Path::new(&self.workspace_path);
        if !matches!(
            (binding.provider.as_str(), binding.binding_scope.as_str()),
            ("codex", "codex_cli") | ("claude", "claude_cli")
        ) || binding.subagent.is_some()
            || !binding.roles.contains("worker")
            || !uuid::Uuid::parse_str(&binding.conversation)
                .is_ok_and(|id| !id.is_nil() && id.to_string() == binding.conversation)
            || !path.is_absolute()
            || path.parent().is_none()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
            || path.components().collect::<PathBuf>().to_str() != Some(self.workspace_path.as_str())
            || self.workspace_path.len() > 4000
            || self.workspace_path.chars().any(char::is_control)
        {
            return Err(InvalidIdentity);
        }
        Ok(())
    }

    pub fn digest(&self, arguments: Option<&serde_json::Value>) -> Result<Digest, InvalidIdentity> {
        Digest::canonical(&serde_json::json!({"setup":self,"arguments":arguments}))
    }
}

pub fn identifier_valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

pub const FULL_AGENT_CAPABILITY: &str = "full";

pub fn capability_is_full(capabilities: &BTreeSet<String>) -> bool {
    capabilities.len() == 1 && capabilities.contains(FULL_AGENT_CAPABILITY)
}

pub fn capabilities_valid(capabilities: &BTreeSet<String>) -> bool {
    if capabilities.contains(FULL_AGENT_CAPABILITY) {
        return capability_is_full(capabilities);
    }
    capabilities.iter().all(|name| capability_valid(name))
}

/// The caller must supply a capability and role from a trusted action declaration.
pub fn capability_allows(capabilities: &BTreeSet<String>, name: &str, worker: bool) -> bool {
    name != FULL_AGENT_CAPABILITY
        && if capabilities.contains(FULL_AGENT_CAPABILITY) {
            worker && capability_is_full(capabilities)
        } else {
            capabilities.contains(name)
        }
}

fn unique_capabilities<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeSet<String>, D::Error> {
    let names = Vec::<String>::deserialize(deserializer)?;
    let count = names.len();
    let capabilities: BTreeSet<_> = names.into_iter().collect();
    if capabilities.len() != count {
        return Err(serde::de::Error::custom("duplicate capability"));
    }
    Ok(capabilities)
}

fn capability_valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
}

#[cfg(test)]
mod tests;
