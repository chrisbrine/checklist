use super::*;

pub(super) struct PrecomputedTags {
    pub(super) plain: String,
    pub(super) bucketed: String,
}

/// Deterministic, unsalted strong ETag computed strictly from `(state, scope, query, fence)`
/// before running page queries. Satisfies Mac `isStrongChecklistETag` (`"1-<64 hex>"`).
pub(super) fn deterministic_tag(
    state: &ReadState<'_>,
    project: Option<&str>,
    cursor: Option<&str>,
    validator: &str,
    bucket: Option<i64>,
) -> Result<String, Error> {
    let digest = Digest::canonical(&(
        "checklist-ticket-page-v2",
        state.key,
        &state.binding,
        project,
        cursor,
        validator,
        bucket,
    ))?;
    Ok(format!("\"1-{digest}\""))
}

pub(super) fn precompute(
    input: &Input,
    state: &ReadState<'_>,
    project: Option<&str>,
    validator_base: &str,
    now: i64,
) -> Result<Option<PrecomputedTags>, Error> {
    if input.http_summary.is_none() || input.ids.is_some() {
        return Ok(None);
    }
    let cursor = input.cursor.as_deref();
    let plain = deterministic_tag(state, project, cursor, validator_base, None)?;
    let bucketed = deterministic_tag(
        state,
        project,
        cursor,
        validator_base,
        Some(now.div_euclid(3600)),
    )?;
    Ok(Some(PrecomputedTags { plain, bucketed }))
}

pub(super) fn match_previous<'a>(
    input: &Input,
    tags: &'a PrecomputedTags,
) -> Option<&'a str> {
    let previous = input.http_summary.as_deref().filter(|s| !s.is_empty())?;
    let allow_plain = !input.owner_view() && input.cursor.is_none();
    if allow_plain && tag_in_header(previous, &tags.plain) {
        return Some(tags.plain.as_str());
    }
    tag_in_header(previous, &tags.bucketed).then_some(tags.bucketed.as_str())
}

pub(super) fn attach_tag(
    data: &mut Value,
    tags: Option<PrecomputedTags>,
    cursor_bearing: bool,
) {
    let Some(tags) = tags else {
        return;
    };
    if data.pointer("/tickets_page/overview_requests/0").is_some() {
        return;
    }
    let etag = if cursor_bearing {
        tags.bucketed
    } else {
        tags.plain
    };
    data["_http_ticket_etag"] = json!(etag);
}

fn tag_in_header(tags: &str, expected: &str) -> bool {
    tags.split(',')
        .map(str::trim)
        .any(|tag| tag != "*" && tag.strip_prefix("W/").unwrap_or(tag) == expected)
}

#[cfg(test)]
mod tests;
