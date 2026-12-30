use super::*;
use checklist_api_base::http_reply::conditional_view_response;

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
    Ok(conditional_view_response(
        project,
        &parts.extensions,
        &parts.headers,
        &data,
        tag,
    )?)
}

#[cfg(test)]
use axum::{
    http::{StatusCode, header},
    response::IntoResponse,
};

#[cfg(test)]
mod tests;
