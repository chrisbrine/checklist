//! Origin-bound HTTPS requests and explicit command admission. The server and agent
//! session layer lives in `checklist-client-session`; this module re-exports it.

mod identity;

#[path = "../mcp/mod.rs"]
pub mod mcp;

pub use checklist_client_session::{
    DEFAULT_ORIGIN, INTEGRATION_STDIN_METHOD, PendingCommand, Projection, Server, Session, events,
    integration_stdin::execute_integration_stdin, validate_origin, zeroize_bytes, zeroize_string,
};
pub use checklist_domain::communication::container_relay::WakeContext;
pub use checklist_domain::communication::message_semantics::MessagePurpose;
pub use checklist_domain::identity::{
    CODEX_HANDOFF_REPORT_CAPABILITY, ConflictRoute, ContainerFolder, ContainerWorkspace,
    ConversationProofTarget, Digest, Envelope, FolderBind, FolderPeer, MachineHost,
    MachinePlatform, RouteConflictReport, Signature, encode_secret,
};
pub use identity::{
    Attestor, BrokerBinding, Enrollment, Installation, Machine, PendingConversationProof,
    validate_conversation_proof_reply,
};

use checklist_client_session::bearer;
use checklist_client_transport::command::CommandRequest;
use checklist_client_transport::command::safe_segment;
pub(crate) use checklist_client_transport::command::{canonical_id, known_outcome, validate_name};
pub(crate) use checklist_client_transport::http::{
    read_issuer_reply, read_reply, read_success, send, with_json,
};

pub(crate) use checklist_client_transport::REQUEST_TIME;
pub use checklist_client_transport::command::Admission;
pub(crate) use checklist_client_transport::command::MAX_COMMAND_ADMISSION_BYTES;
pub use checklist_client_transport::{Error, FRAME_BYTES};
