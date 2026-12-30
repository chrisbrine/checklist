use super::*;

pub(super) fn validate(input: &Prepare, explicit: Option<&str>) -> Result<(), Fault> {
    let has_subject = input.task_id.is_some() || input.triage_id.is_some() || explicit.is_some();
    if !has_subject
        || (explicit.is_some() && input.audience.is_some())
        || input
            .task_id
            .as_deref()
            .is_some_and(|value| !identifier_valid(value))
        || input
            .triage_id
            .as_deref()
            .is_some_and(|value| !identifier_valid(value))
        || input
            .reply_to
            .as_deref()
            .is_some_and(|value| !identifier_valid(value))
        || input.body.trim().is_empty()
        || input.body.contains('\0')
        || input.selections.len() > MAX_MENTIONS
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

pub(super) fn selections(
    tokens: &[mentions::Token<'_>],
    selections: Vec<Selection>,
) -> Result<BTreeMap<(usize, usize), Target>, Fault> {
    let mut selected = BTreeMap::new();
    for entry in selections {
        if !tokens
            .iter()
            .any(|token| (entry.start, entry.end) == (token.start, token.end))
            || selected
                .insert((entry.start, entry.end), entry.target)
                .is_some()
        {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
    }
    Ok(selected)
}

pub(super) fn resolve(
    tokens: Vec<mentions::Token<'_>>,
    choices: &[Candidate],
    mut selected: BTreeMap<(usize, usize), Target>,
) -> Result<(Vec<Value>, Vec<Target>, bool), Fault> {
    let mut results = Vec::new();
    let mut targets = Vec::new();
    let mut unresolved = false;
    for token in tokens {
        let choices: Vec<_> = choices
            .iter()
            .filter(|choice| choice.queries.contains(token.query))
            .collect();
        let chosen = match selected.remove(&(token.start, token.end)) {
            Some(target) if choices.iter().any(|choice| choice.target == target) => Some(target),
            Some(_) => return Err(Fault::code("RECIPIENT_CHANGED")),
            None if choices.len() == 1 => Some(choices[0].target.clone()),
            None => None,
        };
        let mut result = json!({
            "start":token.start,"end":token.end,"query":token.query,
            "candidates":choices.iter().map(|choice| &choice.description).collect::<Vec<_>>(),
            "state":if chosen.is_some() { "resolved" } else if choices.is_empty() { "not_found" } else { "ambiguous" },
        });
        if let Some(target) = chosen {
            result["target"] = json!(target);
            push_unique_item(&mut targets, target);
        } else {
            unresolved = true;
        }
        results.push(result);
    }
    Ok((results, targets, unresolved))
}

fn push_unique_item<T: PartialEq>(items: &mut Vec<T>, item: T) {
    if !items.contains(&item) {
        items.push(item);
    }
}

pub(super) fn verify_plan(
    plan: &Plan,
    input: &ConsumeInput<'_>,
    incarnation: Uuid,
    sender: &Value,
) -> Result<(), Fault> {
    let expected_audience = input.audience.map(Audience::wire);
    if plan.body_sha256 != Digest::hash(input.body.as_bytes())
        || plan.parser != PARSER_VERSION
        || plan.task_id.as_deref() != input.task
        || plan.triage_id.as_deref() != input.triage
        || plan.audience.as_deref() != expected_audience
        || plan.explicit.as_deref() != input.explicit
        || plan.reply_to.as_deref() != input.reply_to
        || plan.incarnation != incarnation
        || &plan.sender != sender
        || plan.targets.len() > MAX_MENTIONS
    {
        return Err(Fault::code("RECIPIENT_CHANGED"));
    }
    Ok(())
}
