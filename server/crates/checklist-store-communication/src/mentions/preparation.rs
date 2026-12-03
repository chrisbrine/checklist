use super::*;

pub(super) fn validate(input: &Prepare) -> Result<(), Fault> {
    if !identifier_valid(&input.task_id)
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
            if !targets.contains(&target) {
                targets.push(target);
            }
        } else {
            unresolved = true;
        }
        results.push(result);
    }
    Ok((results, targets, unresolved))
}
