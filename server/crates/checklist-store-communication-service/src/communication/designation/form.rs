//! CL-532: the one owner decision that designates the Checklist orchestrator.
//!
//! A worker writes the request, so free text in it cannot show the owner's intent:
//! an option label or a typed sentence can answer an unrelated question. Only one
//! fixed question counts. It names the requesting session and the all-projects
//! scope, and the owner picks `Grant` or `Decline`. Nothing else in the form can
//! add to or contradict that choice.

#[cfg(test)]
mod tests;

use serde_json::Value;

/// The option that grants the designation, and the label the owner sees.
pub(super) const GRANT: (&str, &str) = ("grant", "Grant");
/// The option that declines it.
const DECLINE: (&str, &str) = ("decline", "Decline");
const QUESTION_KEYS: [&str; 7] = [
    "id",
    "prompt",
    "type",
    "options",
    "required",
    "multiple",
    "allow_custom",
];

/// The only prompt that can designate `session`: it names the grantee and the scope.
fn designation_prompt(session: &str) -> String {
    format!("Grant this session ({session}) access to all projects as the Checklist orchestrator?")
}

/// Why an answered request does not designate the session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Refusal {
    /// The form is not exactly the designation question for this session.
    NotDesignationRequest,
    /// The owner did not choose `Grant`.
    NoGrantInAnswer,
}

impl Refusal {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::NotDesignationRequest => "not_designation_request",
            Self::NoGrantInAnswer => "no_grant_in_answer",
        }
    }
}

/// The owner's grant, or why there is none. `form` is the stored request form and
/// `response` the owner's complete response to that form revision.
pub(super) fn designation_grant(
    form: &Value,
    response: &Value,
    session: &str,
) -> Result<(), Refusal> {
    let question = designation_question(form, session).ok_or(Refusal::NotDesignationRequest)?;
    match response["answers"].as_array().map(Vec::as_slice) {
        Some([answer])
            if answer["question_id"] == question["id"]
                && answer["option_ids"] == serde_json::json!([GRANT.0])
                && answer["custom_text"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty()
                && answer.get("text").is_none() =>
        {
            Ok(())
        }
        _ => Err(Refusal::NoGrantInAnswer),
    }
}

/// The form's single question when it is exactly the fixed designation question.
fn designation_question<'a>(form: &'a Value, session: &str) -> Option<&'a Value> {
    let empty = |key: &str| {
        form.get(key)
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
    };
    if !empty("file_requests") || form.get("command").is_some() {
        return None;
    }
    let [question] = form["questions"].as_array()?.as_slice() else {
        return None;
    };
    let fixed = question
        .as_object()?
        .keys()
        .all(|key| QUESTION_KEYS.contains(&key.as_str()))
        && question["type"] == "choice"
        && question["prompt"] == designation_prompt(session).as_str()
        && question.get("required").is_none_or(|v| *v == true)
        && question.get("multiple").is_none_or(|v| *v == false)
        && question.get("allow_custom").is_none_or(|v| *v == false)
        && question["options"]
            == serde_json::json!([
                {"id": GRANT.0, "label": GRANT.1},
                {"id": DECLINE.0, "label": DECLINE.1}
            ]);
    fixed.then_some(question)
}
