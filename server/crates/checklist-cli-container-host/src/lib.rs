//! Nalgrove container host: admit an MCP shim from a named Fleet container.
//!
//! The root host service reads the shim's kernel identity from the host `/proc`,
//! checks that its parent is a configured Claude Code or Codex provider in the same
//! container, checks the stdio pipe holders and finds the provider's conversation ID.
//! One container is one trust domain (owner decision, 8 Dec 2026).

pub mod admission;
#[cfg(any(target_os = "linux", test))]
mod broker;
#[cfg(target_os = "linux")]
mod catalog;
pub mod config;
#[cfg(target_os = "linux")]
pub mod contained;
pub mod container;
pub mod conversation;
#[cfg(any(target_os = "linux", test))]
mod gate;
#[cfg(target_os = "linux")]
mod machine;
pub mod passing;
pub mod procfs;
#[cfg(target_os = "linux")]
mod relay;
#[cfg(target_os = "linux")]
pub mod service;
pub mod shim;
#[cfg(any(target_os = "linux", test))]
pub mod staging;
pub mod stdio;

/// Why the host refuses a channel. The code goes to the shim; no path or value does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The peer is in no configured container.
    UnknownContainer,
    /// The peer's namespaces do not match the live container.
    WrongContainer,
    /// The peer runs as a user other than the configured container user.
    WrongUser,
    /// The peer is not the root-owned shim executable.
    UnknownShim,
    /// The shim's parent is not a configured provider in the same container.
    UnknownProcess,
    /// A process other than the provider, the shim and the host holds a stdio pipe.
    ExtraHolder,
    /// The working directory does not identify exactly one approved workspace of the issuer.
    NoWorkspace,
    /// The container has the maximum number of live channels.
    Busy,
    /// The host admitted the channel but serves no MCP in diagnostics mode.
    DiagnosticsOnly,
    /// The call carries no conversation key, or no transcript or rollout matches it.
    NoSessionId,
    /// More than one transcript or rollout matches.
    AmbiguousSession,
    /// The issuer does not permit the shared Codex app-server route.
    CodexSharedModeDisabled,
    /// A shared Codex call lacks a canonical native thread selector.
    CodexThreadRequired,
    /// The app-server has no live rollout for the selected thread.
    CodexRolloutMissing,
    /// The held rollout is stale, changed, unreadable or outside the proof bounds.
    CodexRolloutUnproven,
    /// The shim or rollout workspace differs from the admitted root.
    CodexWorkspaceMismatch,
    /// The kernel or Docker state is not readable.
    Unavailable,
}

impl Refusal {
    /// The stable code that the shim reports.
    pub fn code(self) -> &'static str {
        match self {
            Self::UnknownContainer => "UNKNOWN_CONTAINER",
            Self::WrongContainer => "WRONG_CONTAINER",
            Self::WrongUser => "WRONG_USER",
            Self::UnknownShim => "UNKNOWN_SHIM",
            Self::UnknownProcess => "UNKNOWN_PROCESS",
            Self::ExtraHolder => "EXTRA_HOLDER",
            Self::NoWorkspace => "NO_WORKSPACE",
            Self::Busy => "HOST_BUSY",
            Self::DiagnosticsOnly => "DIAGNOSTICS_ONLY",
            Self::NoSessionId => "NO_SESSION_ID",
            Self::AmbiguousSession => "AMBIGUOUS_SESSION",
            Self::CodexSharedModeDisabled => "CODEX_SHARED_MODE_DISABLED",
            Self::CodexThreadRequired => "CODEX_THREAD_REQUIRED",
            Self::CodexRolloutMissing => "CODEX_ROLLOUT_MISSING",
            Self::CodexRolloutUnproven => "CODEX_ROLLOUT_UNPROVEN",
            Self::CodexWorkspaceMismatch => "CODEX_WORKSPACE_MISMATCH",
            Self::Unavailable => "HOST_UNAVAILABLE",
        }
    }
}

impl From<std::io::Error> for Refusal {
    fn from(_: std::io::Error) -> Self {
        Self::Unavailable
    }
}
