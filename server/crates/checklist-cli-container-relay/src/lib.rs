//! Container relay: delivery hints for the sessions that the Nalgrove container host serves.
//!
//! One consumer runs for each container issuer. It reads the issuer's delivery hint
//! stream with the issuer's machine credential; the server sends hints for sessions of
//! the `claude_container` and `codex_container` scopes. The registry knows which live
//! shim channel and provider process serve each enrolled session.
//!
//! - A hint for a live Claude session under T3 can send a pointer to its inbox.
//! - A hint for a session with no live channel goes back to the server as the
//!   inactive-target notice, and the server tells the sender.

pub mod broker;
mod catalog;
pub mod claude_transcripts;
mod consumer;
mod declared;
pub mod docker;
mod file_tail;
mod gate;
pub mod gemini_paths;
pub mod gemini_transcripts;
mod hint;
pub mod mount_path;
mod pickup;
mod refusal;
mod registry;
pub mod route_conflict;
mod session_cache;
mod session_reuse;
mod supervisor;
mod t3;
pub mod workspace_bind;

pub use catalog::{Catalogs, Tools, write_private};
pub use consumer::{HintMachine, MachineSource, hint_renewal_window, spawn};
pub use declared::{DeclaredCatalogs, channel_key};
pub use gate::{Gate, Permit};
pub use refusal::{Refusal, retry_transient_holder};
pub use registry::{Provider, Registration, Registry, Serving};
pub use session_cache::{ConversationTarget, SessionCache, SessionKey};
pub use session_reuse::{
    ActiveSession, EnrollmentFailure, ReuseTarget, accept_loop, read_only_socket_path,
    resume_or_enroll, spawn_accept,
};
pub use supervisor::{RECHECK_BOUND, Supervisor};
pub use t3::ProcessProbe;
