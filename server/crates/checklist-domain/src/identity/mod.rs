//! Validated wire inputs and signatures for the identity protocol.

mod binding;
mod proof;

pub use binding::{
    Audience, BrokerBinding, ConversationProofTarget, EnrollmentPurpose, EnrollmentTarget,
    KeyPurpose, MachineApproval, PROJECT_SETUP, PROJECT_SETUP_METHOD, Permission,
    SignedConversationLocation, WorkspaceApproval, WorkspaceSetup, capabilities_valid,
    identifier_valid,
};
pub use proof::{Digest, Envelope, Origin, PublicKey, Signature, decode_secret, encode_secret};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidIdentity;

impl std::fmt::Display for InvalidIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid identity input")
    }
}

impl std::error::Error for InvalidIdentity {}
