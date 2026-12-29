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
pub mod gemini_paths;
pub mod gemini_transcripts;
mod hint;
mod pickup;
mod refusal;
mod registry;
pub mod route_conflict;
mod session_cache;
mod session_reuse;
mod supervisor;
mod t3;

pub use catalog::{CatalogMode, Catalogs, Tools, write_private};
pub use checklist_cli_container_folder::{EnrollRefusal, FolderNotice, bind as workspace_bind};
pub use consumer::{HintMachine, MachineSource, hint_renewal_window, spawn_on};
pub use declared::{DeclaredCatalogs, channel_key};
pub use refusal::{Refusal, retry_transient_holder, unavailable};
pub use registry::{Provider, Registration, Registry, Serving};
pub use session_cache::{ConversationTarget, SessionCache, SessionKey};
#[cfg(unix)]
pub use session_reuse::accept_loop;
pub use session_reuse::{
    ActiveSession, EnrollmentFailure, ReuseTarget, read_only_socket_path, resume_or_enroll,
};
pub use supervisor::{RECHECK_BOUND, Supervisor};
pub use t3::ProcessProbe;
