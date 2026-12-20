//! Pending policy revision checks shared by owner and worker acknowledgments.

use super::*;

pub(super) fn require_positive_revision(value: &Value, field: &'static str) -> Result<i64, Fault> {
    let hint = "Read the current attempt or policy revision and pass it in the request.";
    value
        .as_i64()
        .filter(|r| *r > 0)
        .ok_or_else(|| projects::revision_required(field, hint))
}

pub(super) fn policy_changed(version: i64) -> Fault {
    Fault::Rule("POLICY_CHANGED", json!({"pending_policy_revision":version}))
}

pub(super) fn pending_policy<'a>(
    ticket: &'a Value,
    attempt: Option<&'a FencedAttempt<'_>>,
) -> Result<(i64, &'a Value), Fault> {
    let ticket_revision = ticket["pending_policy_revision"].as_i64();
    let ticket_policy = ticket.get("pending_policy_snapshot");
    let (version, policy) = match attempt {
        Some(attempt) => {
            let policy = &attempt.pending.details["pending_policy_snapshot"];
            if ticket_revision.is_some_and(|revision| revision != attempt.version)
                || ticket_policy.is_some_and(|snapshot| snapshot != policy)
            {
                return Err(policy_changed(ticket_revision.unwrap_or(attempt.version)));
            }
            (Some(attempt.version), Some(policy))
        }
        None => (ticket_revision, ticket_policy),
    };
    Ok((
        version.ok_or_else(|| Fault::code("INVALID_TRANSITION"))?,
        policy
            .filter(|policy| policy.is_object())
            .ok_or(Error::Conflict)?,
    ))
}
