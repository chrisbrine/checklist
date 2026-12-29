//! Origin-bound HTTPS requests and explicit command admission. The server and agent
//! session layer lives in `checklist-client-session`; this module re-exports it.

mod identity;

#[path = "../mcp/mod.rs"]
pub mod mcp;

pub use checklist_client_session::{
    DEFAULT_ORIGIN, INTEGRATION_STDIN_METHOD, ParsedIntegrationStdin, PendingCommand, Projection,
    Server, Session, StagedIntegrationStdin, channel_verification_error, events,
    execute_integration_stdin, validate_origin, zeroize_bytes, zeroize_string,
};
pub use checklist_container_folder::{
    ContainerFolder, ContainerWorkspace, FolderAnswer, FolderBind, FolderMarks, FolderPeer,
    FolderState, LastingFolder,
};
pub use checklist_domain::communication::container_relay::WakeContext;
pub use checklist_domain::communication::message_semantics::MessagePurpose;
pub use checklist_domain::identity::{
    CODEX_HANDOFF_REPORT_CAPABILITY, ConflictRoute, ConversationProofTarget, Digest, Envelope,
    MachineHost, MachinePlatform, RouteConflictReport, Signature, encode_secret,
};
pub use identity::{
    Attestor, BrokerBinding, Enrollment, Installation, Machine, PendingConversationProof,
    validate_conversation_proof_reply,
};

use checklist_client_session::bearer;
pub(crate) use checklist_client_transport::REQUEST_TIME;
pub use checklist_client_transport::command::Admission;
use checklist_client_transport::command::{CommandRequest, safe_segment};
pub(crate) use checklist_client_transport::command::{
    MAX_COMMAND_ADMISSION_BYTES, canonical_id, known_outcome, validate_name,
};
pub(crate) use checklist_client_transport::http::{
    read_issuer_reply, read_reply, read_success, send, with_json,
};
pub use checklist_client_transport::{Error, FRAME_BYTES};
