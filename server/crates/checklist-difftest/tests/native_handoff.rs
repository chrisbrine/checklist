//! 6E runs only against a disposable database with synthetic host observations.

#[cfg(feature = "assembled-3i")]
#[path = "identity/fixtures.rs"]
#[allow(
    dead_code,
    reason = "this gate uses only the attestation and owner-signing fixtures"
)]
mod identity_fixture;
#[cfg(feature = "assembled-3i")]
#[path = "native_handoff/service.rs"]
mod service;
