use super::*;
use checklist_store_projects::detail::Detail;
use checklist_store_tickets::compact;

const TEXT_CHAR_LIMIT: usize = 4000;
const ARRAY_FILTER_LIMIT: usize = 200;

pub(super) fn validate(input: &Input, state: &ReadState<'_>) -> Result<(), Fault> {
    let view = input.view.as_ref();
    let owner_view = view.is_some();
    if owner_view && !state.owner {
        return Err(Error::Unauthorized.into());
    }
    if let Some(view) = view {
        validate_view(view)?;
    }
    validate_locale(input.locale())?;
    let query = if owner_view {
        input.text.trim()
    } else {
        &input.text
    };
    validate_query_inputs(input, query)
}

fn validate_query_inputs(input: &Input, query: &str) -> Result<(), Fault> {
    if query.chars().count() > TEXT_CHAR_LIMIT || query.contains('\0') {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({
                "field": "text",
                "limit": TEXT_CHAR_LIMIT,
                "unit": "characters",
                "expected": "at most 4000 characters without NUL"
            }),
        ));
    }
    if input.status_ids.len() > ARRAY_FILTER_LIMIT {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "status_ids", "limit": ARRAY_FILTER_LIMIT}),
        ));
    }
    if input.keys.as_deref().is_some_and(invalid_keys) {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "keys", "limit": ARRAY_FILTER_LIMIT}),
        ));
    }
    if input
        .facets
        .as_deref()
        .is_some_and(|mode| !matches!(mode, "all" | "none"))
        || (input.ids.is_some() && input.cursor.is_some())
        || input.ids.as_deref().is_some_and(invalid_ids)
    {
        return Err(Error::InvalidInput.into());
    }
    Ok(())
}

fn invalid_keys(keys: &[String]) -> bool {
    keys.len() > 200
        || keys
            .iter()
            .any(|key| key.is_empty() || key.len() > 4000 || key.contains('\0'))
}

fn invalid_ids(ids: &[String]) -> bool {
    use checklist_domain::browser_selector::identifier_valid as valid;
    let mut seen = HashSet::with_capacity(ids.len());
    ids.is_empty() || ids.len() > 50 || ids.iter().any(|id| !valid(id) || !seen.insert(id.as_str()))
}

pub(super) fn ids<'a>(
    p: Option<&'a str>,
    owner_view: bool,
    projects: &'a [ProjectRevision],
    state: &'a ReadState<'_>,
) -> Result<Vec<&'a str>, Fault> {
    if let Some(p) = p {
        Ok(vec![p])
    } else if !owner_view {
        let [(bound, _)] = state.grants else {
            return Err(Error::Unauthorized.into());
        };
        Ok(vec![bound.as_str()])
    } else {
        Ok(projects
            .iter()
            .filter(|row| !row.archived)
            .map(|row| row.id.as_str())
            .collect())
    }
}
pub(super) async fn resolve_groups(
    db: &mut PgConnection,
    input: &mut Input,
    ids: &[&str],
) -> Result<(), Fault> {
    use checklist_store_projects::keys::{KeyKind, resolve_in_projects};
    if let Some(epic) = input.epic_id.as_deref() {
        input.epic_id = Some(resolve_in_projects(db, ids, KeyKind::Epic, "epic_id", epic).await?);
    }
    if let Some(triage) = input.triage_id.as_deref() {
        input.triage_id =
            Some(resolve_in_projects(db, ids, KeyKind::Triage, "triage_id", triage).await?);
    }
    if let Some(view) = input.view.as_mut() {
        if let Some(epic) = group_reference(view.epic_id.as_deref()) {
            view.epic_id =
                Some(resolve_in_projects(db, ids, KeyKind::Epic, "epic_id", epic).await?);
        }
        if let Some(triage) = group_reference(view.triage_id.as_deref()) {
            view.triage_id =
                Some(resolve_in_projects(db, ids, KeyKind::Triage, "triage_id", triage).await?);
        }
    }
    Ok(())
}

/// The requested row projection. Owner views have their own projection and refuse compact.
fn detail(input: &Input) -> Result<Detail, Fault> {
    let detail = Detail::parse(input.detail_level.as_ref())?;
    if input.owner_view() && detail == Detail::Compact {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field":"detail_level","expected":"full or omitted with an owner view"}),
        ));
    }
    Ok(detail)
}

fn validate_locale(locale: &str) -> Result<(), Fault> {
    if locale.len() > 64
        || locale.is_empty()
        || !locale
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(Error::InvalidInput.into());
    }
    Ok(())
}

fn validate_view(view: &View) -> Result<(), Fault> {
    use checklist_store_projects::keys::check_ident;
    if let Some(epic) = group_reference(view.epic_id.as_deref()) {
        check_ident("epic_id", epic)?;
    }
    if let Some(triage) = group_reference(view.triage_id.as_deref()) {
        check_ident("triage_id", triage)?;
    }
    if !view.valid() {
        return Err(Error::InvalidInput.into());
    }
    Ok(())
}

fn group_reference(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !matches!(*value, "all" | "none"))
}

/// A compact reply (CL-639) has concise rows and reports its level beside them.
pub(super) fn compact_reply(data: &mut Value, compact: bool) {
    if !compact {
        return;
    }
    if let Some(tasks) = data["tasks"].as_array_mut() {
        tasks.iter_mut().for_each(compact::compact_row);
    }
    data["detail_level"] = json!(checklist_store_projects::detail::COMPACT);
}

/// The row fields to project and whether the reply is compact: the compact set, the
/// named fields, or none for full rows.
pub(super) async fn selected_fields(
    db: &mut PgConnection,
    ids: &[&str],
    input: &Input,
) -> Result<(BTreeSet<String>, bool), Fault> {
    if detail(input)?.compact(!input.fields.is_empty()) {
        return Ok((compact::FIELDS.map(str::to_owned).into(), true));
    }
    Ok((named_fields(db, ids, &input.fields).await?, false))
}

async fn named_fields(
    db: &mut PgConnection,
    ids: &[&str],
    fields: &[String],
) -> Result<BTreeSet<String>, Fault> {
    if fields.is_empty() {
        return Ok(BTreeSet::new());
    }
    if fields.len() > 200 {
        return Err(Error::InvalidInput.into());
    }
    let known = "id key revision project_id title brief body acceptance acceptance_revision kind readiness effective_readiness status_id status_name status_category status status_reason priority order tag_ids tags planned_assignee assignee assignment_reason epic_id needs_epic starter_fields archived trashed created_at updated_at created_by origin active_attention work_health active_attempt_id active_verification_request_id current_manifest_id completed_at disposition duplicate_of_task_id prerequisites prerequisite_ids required_prerequisite_ids prerequisite_blockers prerequisites_satisfied queue_eligible pickup_eligible canonical_task_id blocked_reason source";
    let mut selected = BTreeSet::from(["id".to_owned(), "key".to_owned(), "revision".to_owned()]);
    let mut valid: BTreeSet<_> = known.split(' ').map(str::to_owned).collect();
    if fields.iter().any(|field| !valid.contains(field)) {
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT keys.key FROM checklist.tickets
             CROSS JOIN LATERAL jsonb_object_keys(details) AS keys(key)
             WHERE project_id=ANY($1::text[])",
        )
        .bind(ids)
        .fetch_all(db)
        .await?;
        valid.extend(stored);
        if fields.iter().any(|field| !valid.contains(field)) {
            return Err(Fault::Rule("INVALID_INPUT", json!({"valid_fields":valid})));
        }
    }
    selected.extend(fields.iter().cloned());
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_limit_counts_unicode_characters_and_names_field_on_refusal() {
        let input = Input::default();
        // 3,951 chars with multibyte code points (> 4,000 UTF-8 bytes) passes.
        let near_limit = format!("{}{}", "…".repeat(43), "a".repeat(3908));
        assert_eq!(near_limit.chars().count(), 3951);
        assert!(near_limit.len() > 4000);
        assert!(validate_query_inputs(&input, &near_limit).is_ok());

        // Exact 4,000-character multibyte boundary (12,000 and 16,000 bytes) passes.
        let exact_three = "…".repeat(4000);
        assert_eq!(exact_three.chars().count(), 4000);
        assert_eq!(exact_three.len(), 12000);
        assert!(validate_query_inputs(&input, &exact_three).is_ok());
        let exact_four = "😀".repeat(4000);
        assert_eq!(exact_four.chars().count(), 4000);
        assert_eq!(exact_four.len(), 16000);
        assert!(validate_query_inputs(&input, &exact_four).is_ok());

        // 4,001 characters (ASCII and multibyte) and embedded NUL refuse with field & limit.
        for bad in ["a".repeat(4001), "…".repeat(4001), "abc\0def".to_owned()] {
            assert_invalid_text_query(&input, &bad);
        }
    }

    fn assert_invalid_text_query(input: &Input, bad: &str) {
        let err = validate_query_inputs(input, bad).unwrap_err();
        let Fault::Rule(code, details) = err else {
            panic!("expected Rule fault, got {err:?}");
        };
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["field"], "text");
        assert_eq!(details["limit"], 4000);
        assert_eq!(details["unit"], "characters");
    }
}
