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
    WorkspaceAlreadyApproved,
    /// The channel's top-level folder no longer has the route it was enrolled through.
    FolderRouteChanged,
    /// The container has the maximum number of live channels.
    Busy,
    /// The host admitted the channel but serves no MCP in diagnostics mode.
    DiagnosticsOnly,
    /// The call carries no conversation key, or no transcript or rollout matches it.
    NoSessionId,
    /// No transcript holds the call yet, and the host still waits for one (CL-820).
    ProofPending,
    /// More than one transcript or rollout matches.
    AmbiguousSession,
    /// The transcript folder has more entries than one look may read (CL-878).
    TranscriptLimit,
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
            Self::WorkspaceAlreadyApproved => "WORKSPACE_ALREADY_APPROVED",
            Self::Busy => "HOST_BUSY",
            Self::DiagnosticsOnly => "DIAGNOSTICS_ONLY",
            Self::Unavailable => "HOST_UNAVAILABLE",
            conversation => conversation.conversation_code(),
        }
    }

    /// Why a Claude call has no proof, for the log of the host.
    pub fn unproved(self) -> &'static str {
        match self {
            Self::TranscriptLimit => {
                "a transcript folder or a subagent folder has more entries than one look may read"
            }
            _ => "no single transcript holds the call, and no proved conversation can stand in",
        }
    }

    fn conversation_code(self) -> &'static str {
        match self {
            Self::NoSessionId | Self::ProofPending => "NO_SESSION_ID",
            Self::AmbiguousSession => "AMBIGUOUS_SESSION",
            Self::TranscriptLimit => "TRANSCRIPT_LIMIT",
            Self::CodexSharedModeDisabled => "CODEX_SHARED_MODE_DISABLED",
            Self::CodexThreadRequired => "CODEX_THREAD_REQUIRED",
            Self::CodexRolloutMissing => "CODEX_ROLLOUT_MISSING",
            Self::CodexRolloutUnproven => "CODEX_ROLLOUT_UNPROVEN",
            Self::CodexWorkspaceMismatch => "CODEX_WORKSPACE_MISMATCH",
            Self::FolderRouteChanged => "FOLDER_ROUTE_CHANGED",
            _ => unreachable!("conversation refusal expected"),
        }
    }
}

/// `HOST_UNAVAILABLE`: the host cannot tell whether the channel is right. The shim gets only the
/// code, so the log gets the reason, on one line.
pub fn unavailable(reason: impl std::fmt::Display) -> Refusal {
    let reason = reason.to_string().replace(char::is_control, " ");
    eprintln!("checklist-container-host: {reason}");
    Refusal::Unavailable
}

impl From<std::io::Error> for Refusal {
    /// The system's error text names no object, so the log also gets the place of the `?`.
    #[track_caller]
    fn from(error: std::io::Error) -> Self {
        let place = std::panic::Location::caller();
        unavailable(format_args!(
            "operating error at {}:{}: {error}",
            place.file(),
            place.line()
        ))
    }
}

/// Bounded rechecks for a transient `O_CLOEXEC` holder between `fork` and `execve`.
const EXTRA_HOLDER_BACKOFF_MS: [u64; 3] = [15, 35, 75];

/// Retry a channel descriptor-holder check only on `Refusal::ExtraHolder`, bounded by
/// both retry count and an outer 400 ms wall-clock deadline.
pub fn retry_transient_holder(
    mut check: impl FnMut() -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
    let mut result = check();
    for delay in EXTRA_HOLDER_BACKOFF_MS {
        if !matches!(result, Err(Refusal::ExtraHolder)) || std::time::Instant::now() >= deadline {
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(delay));
        result = check();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{EXTRA_HOLDER_BACKOFF_MS, Refusal, retry_transient_holder, unavailable};
    use std::{cell::Cell, env, process::Command};

    /// The test runs itself again to read what the log gets.
    #[test]
    fn a_reason_with_a_line_break_stays_one_line() {
        if env::var_os("CHECKLIST_LOG_A_REASON").is_some() {
            unavailable("channel ended: x\nchecklist-container-host: refused WRONG_USER");
            return;
        }
        let logged = Command::new(env::current_exe().unwrap())
            .args(["a_reason_with_a_line_break_stays_one_line", "--nocapture"])
            .env("CHECKLIST_LOG_A_REASON", "yes")
            .output()
            .unwrap();
        let logged = String::from_utf8(logged.stderr).unwrap();
        let line = "checklist-container-host: channel ended: x checklist-container-host: refused WRONG_USER";
        assert!(logged.lines().any(|seen| seen == line), "{logged}");
    }

    #[test]
    fn transient_extra_holder_retries_and_succeeds() {
        let calls = Cell::new(0usize);
        let result = retry_transient_holder(|| {
            let n = calls.get() + 1;
            calls.set(n);
            (n > 2).then_some(()).ok_or(Refusal::ExtraHolder)
        });
        assert_eq!(result, Ok(()));
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn persistent_extra_holder_still_refuses_after_bounded_retries() {
        let calls = Cell::new(0usize);
        let result = retry_transient_holder(|| {
            calls.set(calls.get() + 1);
            Err(Refusal::ExtraHolder)
        });
        assert_eq!(result, Err(Refusal::ExtraHolder));
        assert_eq!(calls.get(), 1 + EXTRA_HOLDER_BACKOFF_MS.len());
    }

    #[test]
    fn non_holder_refusal_does_not_retry() {
        let calls = Cell::new(0usize);
        let result = retry_transient_holder(|| {
            calls.set(calls.get() + 1);
            Err(Refusal::UnknownProcess)
        });
        assert_eq!(result, Err(Refusal::UnknownProcess));
        assert_eq!(calls.get(), 1);
    }
}
