//! State decisions and bounded, target-independent review input validation.

pub use checklist_wire::review_wire::{
    apply_review_snapshot, batch_member_keys_valid, batch_review_target_matches,
    check_instruction_coverage, collect_assessment_artifact_ids, collect_finding_artifact_ids,
    validate_assessment_shape,
};

pub fn check_assessment_row_fields(
    row: &serde_json::Value,
    verdict: Verdict,
) -> Result<(), &'static str> {
    checklist_wire::review_wire::check_assessment_row_fields(row, verdict == Verdict::Pass)
}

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

pub fn finding_severity(value: Option<&serde_json::Value>) -> Option<&'static str> {
    match value.and_then(serde_json::Value::as_str) {
        Some("advice") => Some("advice"),
        Some(
            "blocking" | "critical" | "high" | "normal" | "low" | "info" | "blocker" | "major"
            | "minor",
        ) => Some("blocking"),
        None if value.is_none() => Some("blocking"),
        _ => None,
    }
}

pub fn names_build(description: &str, build: &str) -> bool {
    description.match_indices(build).any(|(start, named)| {
        let boundary = |mut adj: std::str::Chars<'_>| match adj.next() {
            Some(c) if c.is_alphanumeric() || matches!(c, '-' | '_' | '+') => false,
            Some('.' | ':' | '/') => adj
                .find(|c| !matches!(c, '.' | ':' | '/'))
                .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '+'))),
            _ => true,
        };
        let rev: String = description[..start].chars().rev().collect();
        boundary(rev.chars()) && boundary(description[start + named.len()..].chars())
    })
}

pub fn owner_approval_verdict(
    question: &str,
    payload: &serde_json::Value,
    sha: &serde_json::Value,
) -> Result<Verdict, &'static str> {
    let ok = checklist_wire::review_wire::owner_approval_approved(question, payload, sha)?;
    Ok(if ok { Verdict::Pass } else { Verdict::Reject })
}
