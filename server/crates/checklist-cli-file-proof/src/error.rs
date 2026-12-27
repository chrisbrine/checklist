use std::fmt;

/// Path-free machine-host proof error. Every variant maps to a fixed code and
/// static message so no local filesystem path or secret can enter replies or logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProofError {
    InvalidRequest(&'static str),
    OutsideWorkspace,
    SymlinkEscape,
    RootMismatch,
    Missing,
    Changed,
    UnsupportedKind,
    TooLarge,
    Expired,
    Signing,
}

impl ProofError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "INVALID_PROOF_REQUEST",
            Self::OutsideWorkspace => "FILE_OUTSIDE_WORKSPACE",
            Self::SymlinkEscape => "SYMLINK_ESCAPE_REFUSED",
            Self::RootMismatch => "WORKSPACE_ROOT_MISMATCH",
            Self::Missing => "FILE_MISSING",
            Self::Changed => "FILE_CHANGED",
            Self::UnsupportedKind => "UNSUPPORTED_FILE_KIND",
            Self::TooLarge => "FILE_TOO_LARGE",
            Self::Expired => "PROOF_EXPIRED",
            Self::Signing => "SIGNING_FAILED",
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidRequest(reason) => reason,
            Self::OutsideWorkspace => "Chosen item is outside the enrolled workspace",
            Self::SymlinkEscape => "Symbolic links are refused for local workspace references",
            Self::RootMismatch => "Enrolled workspace identity does not match this folder",
            Self::Missing => "Chosen item could not be found inside the workspace",
            Self::Changed => "Chosen item changed while preparing the workspace proof",
            Self::UnsupportedKind => "Chosen item does not match the required file or folder kind",
            Self::TooLarge => "Chosen item exceeds the local reference hashing limit",
            Self::Expired => "Workspace proof expiry must stay within 1 to 60 seconds",
            Self::Signing => "Machine host could not sign or verify the workspace proof",
        }
    }

    pub(crate) fn from_code(code: &str) -> Self {
        match code {
            "FILE_OUTSIDE_WORKSPACE" => Self::OutsideWorkspace,
            "SYMLINK_ESCAPE_REFUSED" => Self::SymlinkEscape,
            "WORKSPACE_ROOT_MISMATCH" => Self::RootMismatch,
            "FILE_MISSING" => Self::Missing,
            "FILE_CHANGED" => Self::Changed,
            "UNSUPPORTED_FILE_KIND" => Self::UnsupportedKind,
            "FILE_TOO_LARGE" => Self::TooLarge,
            "PROOF_EXPIRED" => Self::Expired,
            "INVALID_PROOF_REQUEST" => Self::InvalidRequest("invalid file proof request"),
            _ => Self::Signing,
        }
    }
}

impl fmt::Display for ProofError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for ProofError {}
