use super::*;
pub(super) fn respond(
    project: ProjectResponse,
    parts: &Parts,
    read: Read<'_>,
    ResourceView { mut data, etag }: ResourceView,
) -> Result<Response, ReadError> {
    let tag = if matches!(read, Read::Tickets(_)) {
        data.as_object_mut()
            .and_then(|row| row.remove("_http_ticket_etag"))
    } else {
        (!cursor_bearing(&data) && data.get("tickets_page").is_none())
            .then_some(Value::String(etag))
    };
    let tag = tag.as_ref().and_then(Value::as_str);
    let unchanged = tag.is_some()
        && field(&parts.headers, "if-none-match")?.is_some_and(|tags| {
            tags.split(',')
                .map(str::trim)
                .any(|value| Some(value.strip_prefix("W/").unwrap_or(value)) == tag)
        });
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        project(&parts.extensions, &json!({"data":data}))
    };
    if let Some(tag) = tag.filter(|_| unchanged || response.status().is_success()) {
        let tag = HeaderValue::from_str(tag).map_err(|_| Error::Conflict)?;
        response.headers_mut().insert(header::ETAG, tag);
        cache(&mut response, "private, no-cache");
    } else {
        cache(&mut response, "no-store");
    }
    Ok(response)
}
#[cfg(test)]
mod tests;
