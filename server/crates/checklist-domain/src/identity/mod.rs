//! Validated wire inputs and signatures for the identity protocol.

mod attestation;
mod binding;
mod browser;
mod container_workspace;
mod proof;
mod route_conflict;

pub use crate::browser_write::ProofKind;
pub use attestation::{AttestationError, Attestor, Installation};
pub use binding::{
    Audience, BrokerBinding, ConversationProofTarget, EnrollmentPurpose, EnrollmentTarget,
    FULL_AGENT_CAPABILITY, KeyPurpose, MachineApproval, MachineHost, MachinePlatform,
    PROJECT_SETUP, PROJECT_SETUP_METHOD, Permission, SealedConversationChallenge,
    SignedConversationLocation, WorkspaceApproval, WorkspaceSetup, capabilities_valid,
    capability_allows, capability_is_full, identifier_valid,
};
pub use browser::{
    BROWSER_PROJECT_LIMIT, BrowserCapability, browser_capabilities_valid, browser_issuer_valid,
    browser_login_valid,
};
pub use container_workspace::{ContainerFolder, ContainerWorkspace, FolderBind, FolderPeer};
pub use route_conflict::{ConflictRoute, RouteConflictReport};
pub use proof::{Digest, Envelope, Origin, PublicKey, Signature, decode_secret, encode_secret};

pub const CODEX_HANDOFF_REPORT_CAPABILITY: &str = "codex_handoff_report";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidIdentity;

impl std::fmt::Display for InvalidIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid identity input")
    }
}

impl std::error::Error for InvalidIdentity {}
