//! Package 6C. The gate uses a disposable database and synthetic host observations.

#[path = "../../checklist-cli/src/providers/claude_desktop/peer.rs"]
mod claude_peer;
#[path = "../../checklist-cli/src/providers/codex_desktop/policy.rs"]
mod codex_policy;
#[cfg(feature = "assembled-3i")]
#[path = "identity/fixtures.rs"]
#[allow(
    dead_code,
    reason = "this gate needs only the enrollment and signing helpers"
)]
mod identity_fixture;
#[path = "native_desktop/providers.rs"]
mod providers;
#[cfg(feature = "assembled-3i")]
#[path = "native_desktop/service.rs"]
mod service;
