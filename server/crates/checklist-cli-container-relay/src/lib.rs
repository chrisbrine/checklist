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

mod consumer;
mod hint;
mod pickup;
mod registry;
mod session_cache;
mod t3;

pub use consumer::{MachineSource, spawn};
pub use registry::{Provider, Registration, Registry, Serving};
pub use session_cache::{SessionCache, SessionKey};
pub use t3::ProcessProbe;
