//! Membership effects of work already authorized by the ticket workflow.

#[derive(Clone, Copy, Debug)]
pub enum WorkEvent<'a> {
    Status,
    Claim { review: bool },
    ClaimRecovery { review: bool },
    Submission,
    VerdictReturn { return_triage: Option<&'a str> },
}

#[derive(Clone, Copy, Debug)]
pub struct Membership<'a> {
    pub triage: &'a str,
    pub orchestrated: bool,
    pub return_triage: Option<&'a str>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum MembershipChange<'a> {
    Keep,
    RecordReturn(&'a str),
    Move {
        target: Option<&'a str>,
        exit_reason: &'static str,
        join_reason: &'static str,
        return_triage: Option<&'a str>,
    },
}

pub fn membership_change<'a>(
    current: Option<Membership<'a>>,
    orchestrated_by_caller: Option<&'a str>,
    event: WorkEvent<'a>,
    terminal: Option<&'static str>,
    live_return_triage: Option<&'a str>,
) -> MembershipChange<'a> {
    use MembershipChange::{Keep, Move, RecordReturn};
    if let Some(reason) = terminal {
        return if current.is_some() {
            Move {
                target: None,
                exit_reason: reason,
                join_reason: "",
                return_triage: None,
            }
        } else {
            Keep
        };
    }
    match event {
        WorkEvent::Status => Keep,
        WorkEvent::Submission => current.map_or(Keep, |member| RecordReturn(member.triage)),
        WorkEvent::ClaimRecovery { .. } if orchestrated_by_caller.is_none() => Keep,
        WorkEvent::Claim { review } | WorkEvent::ClaimRecovery { review } => {
            if current.map(|member| member.triage) == orchestrated_by_caller
                || orchestrated_by_caller.is_none()
                    && current.is_some_and(|member| member.orchestrated)
            {
                return Keep;
            }
            Move {
                target: orchestrated_by_caller,
                exit_reason: if current.is_some_and(|member| member.orchestrated) {
                    "other_orchestrator"
                } else {
                    "plan_claim"
                },
                join_reason: if review {
                    "orchestrator_review_claim"
                } else {
                    "orchestrator_claim"
                },
                return_triage: current
                    .and_then(|member| member.return_triage.or(review.then_some(member.triage))),
            }
        }
        WorkEvent::VerdictReturn { .. }
            if current.map(|member| member.triage) == live_return_triage =>
        {
            Keep
        }
        WorkEvent::VerdictReturn { .. } => Move {
            target: live_return_triage,
            exit_reason: "verdict_return",
            join_reason: "verdict_return",
            return_triage: None,
        },
    }
}
