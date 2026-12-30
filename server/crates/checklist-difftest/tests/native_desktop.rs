//! Package 6C. The gate uses a disposable database and synthetic host observations.

#[path = "../../checklist-cli-native-claude/src/providers/claude_desktop/peer.rs"]
pub mod claude_peer;
#[path = "../../checklist-cli-native-codex/src/providers/codex_desktop/policy.rs"]
pub mod codex_policy;
#[cfg(feature = "assembled-3i")]
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "native_desktop/providers.rs"]
mod providers;
#[cfg(feature = "assembled-3i")]
#[path = "native_desktop/service.rs"]
mod service;
