use super::*;
use checklist_store_projects::resource_etag;
use uuid::Uuid;

pub(super) fn tag_response(
    data: &mut Value,
    input: &Input,
    state: &ReadState<'_>,
    project: Option<&str>,
    validator: &str,
) -> Result<(), Error> {
    let Some(previous) = input.http_summary.as_deref() else {
        return Ok(());
    };
    if input.ids.is_some() || data.pointer("/tickets_page/overview_requests/0").is_some() {
        return Ok(());
    }
    let base = resource_etag(
        &state.binding,
        "task_list",
        project,
        &json!(input.cursor),
        data,
        Some(validator),
    )?;
    data["_http_ticket_etag"] = match matching_tag(previous, &base) {
        Some(tag) => json!(tag),
        None => json!(page_tag(&base, &Uuid::new_v4().simple().to_string())?),
    };
    Ok(())
}

fn matching_tag<'a>(tags: &'a str, base: &str) -> Option<&'a str> {
    tags.split(',')
        .map(str::trim)
        .map(|tag| tag.strip_prefix("W/").unwrap_or(tag))
        .find(|tag| {
            let salt = tag.split_once('-').and_then(|(_, rest)| rest.get(..32));
            salt.is_some_and(|salt| page_tag(base, salt).is_ok_and(|expected| expected == *tag))
        })
}

// Give every emitted page its own tag and check previous tags against current content.
fn page_tag(base: &str, salt: &str) -> Result<String, Error> {
    let (revision, _) = base.split_once('-').ok_or(Error::Conflict)?;
    let digest = Digest::canonical(&(base, salt))?.to_string();
    Ok(format!("{revision}-{salt}{}\"", &digest[..32]))
}

#[cfg(test)]
mod tests;
