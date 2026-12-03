use super::*;
pub(super) struct AnswerInput<'a> {
    pub action: &'a str,
    pub partial: bool,
    pub requires_complete: bool,
    pub complete: bool,
    pub explanation: &'a str,
    pub answers: Vec<Value>,
    pub current_identity: String,
}
pub(super) fn input<'a>(request: &Request, args: &'a Value) -> Result<AnswerInput<'a>, Fault> {
    let action = optional_text(args, "response", 32)?
        .or(optional_text(args, "action", 32)?)
        .unwrap_or("answered");
    if !matches!(
        action,
        "answered" | "send" | "clarification" | "clarify" | "cannot_do"
    ) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let current_identity = form_identity(&request.form)?;
    if optional_text(args, "form_identity", 128)?.is_some_and(|s| s != current_identity) {
        return Err(Fault::code("REQUEST_CHANGED"));
    }
    let is_answer = matches!(action, "answered" | "send");
    let partial = flag(args, "partial", false)?;
    if partial && !is_answer {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let requires_complete = is_answer && !partial;
    let explanation = answer_text(args, &["explanation"], 16000)?;
    if !is_answer && explanation.trim().is_empty() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let answers = validated_answers(&request.form, args, requires_complete)?;
    let not_checked = answers.iter().any(|a| a["result"] == "not_checked");
    if is_answer && not_checked && explanation.trim().is_empty() {
        return Err(Fault::code("ANSWER_INCOMPLETE"));
    }
    let complete = requires_complete && !not_checked;

    Ok(AnswerInput {
        action,
        partial,
        requires_complete,
        complete,
        explanation,
        answers,
        current_identity,
    })
}
