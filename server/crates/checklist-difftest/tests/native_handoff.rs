//! 6E runs only against a disposable database with synthetic host observations.

#[cfg(feature = "assembled-3i")]
pub use checklist_difftest_support::identity as identity_fixture;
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

#[path = "native_handoff/native_proof_level.rs"]
mod suite_native_proof_level;
#[path = "proof_fix8_sender_notice/mod.rs"]
mod suite_proof_fix8_sender_notice;
#[path = "conversation_proof/mod.rs"]
mod suite_conversation_proof;
