//! 6E runs only against a disposable database with synthetic host observations.

#[cfg(feature = "assembled-3i")]
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[cfg(feature = "assembled-3i")]
#[path = "native_handoff/prompt_contract.rs"]
mod prompt_contract;
#[cfg(feature = "assembled-3i")]
#[path = "native_handoff/prompt_setup_contract.rs"]
mod prompt_setup_contract;
#[cfg(feature = "assembled-3i")]
#[path = "native_handoff/schema_contract.rs"]
mod schema_contract;
#[cfg(feature = "assembled-3i")]
#[path = "native_handoff/service.rs"]
mod service;
#[cfg(feature = "assembled-3i")]
#[path = "native_handoff/status_contract.rs"]
mod status_contract;
