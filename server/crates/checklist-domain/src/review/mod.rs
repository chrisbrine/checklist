//! State decisions and bounded, target-independent review input validation.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Pass,
    Reject,
    ReviewerBlocked,
    ImplementationBlocked,
    EvidenceMissing,
    NotRun,
}

impl Verdict {
    pub fn parse(verdict: &str, blocked_on: Option<&str>) -> Result<Self, &'static str> {
        match (verdict, blocked_on) {
            ("pass", None) => Ok(Self::Pass),
            ("reject", None) => Ok(Self::Reject),
            ("blocked", None | Some("reviewer")) => Ok(Self::ReviewerBlocked),
            ("blocked", Some("implementation")) => Ok(Self::ImplementationBlocked),
            ("evidence_missing", None) => Ok(Self::EvidenceMissing),
            ("not_run", None) => Ok(Self::NotRun),
            _ => Err("INVALID_INPUT"),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Reject => "reject",
            Self::ReviewerBlocked | Self::ImplementationBlocked => "blocked",
            Self::EvidenceMissing => "evidence_missing",
            Self::NotRun => "not_run",
        }
    }

    pub fn request_state(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Reject => "reject",
            Self::ReviewerBlocked => "queued",
            Self::ImplementationBlocked | Self::EvidenceMissing | Self::NotRun => "returned",
        }
    }

    pub fn returns_implementation(self) -> bool {
        self.request_state() == "returned"
    }

    pub fn blocked_on(self) -> Option<&'static str> {
        match self {
            Self::ReviewerBlocked => Some("reviewer"),
            Self::ImplementationBlocked => Some("implementation"),
            _ => None,
        }
    }
}
