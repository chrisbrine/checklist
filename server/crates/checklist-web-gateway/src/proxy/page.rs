use super::*;

impl Gateway {
    pub(super) async fn verify_upstream(&self) -> Result<(), StatusCode> {
        let access = self
            .identity
            .access(&self.api)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let probe_id = crate::wire::random::<16>().map_err(|_| UNAVAILABLE)?;
        let read = ReadRequest {
            route: Route::Projects,
            caller: admission::Caller::Owner,
            login: &self.config.expected_login,
            path: "/v1/projects",
            query: Vec::new(),
            cookie: None,
            last_event_id: None,
            validator: None,
            byte_limit: upstream::PAGE_BYTES,
            received_text: false,
        };
        let reply = self.send(&read, &probe_id, &access).await?;
        if reply.status() != StatusCode::OK
            || !upstream::content_type(reply.headers(), "application/json")
        {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }
}

pub(super) async fn response(
    read: &ReadRequest<'_>,
    session: &Session,
    receipt: &mut Receipt,
    reply: reqwest::Response,
) -> Result<Response, StatusCode> {
    let status = reply.status();
    let tag = reply
        .headers()
        .get(header::ETAG)
        .filter(|value| {
            value
                .to_str()
                .is_ok_and(crate::browser_protocol::strong_etag)
        })
        .cloned();
    if status == StatusCode::NOT_MODIFIED {
        let tag = tag
            .filter(|value| Some(value.as_bytes()) == read.validator.map(str::as_bytes))
            .ok_or(BAD_GATEWAY)?;
        let mut response = status.into_response();
        response.headers_mut().insert(header::ETAG, tag);
        return Ok(response);
    }
    if let Some(refused) = admit_status(read.route, session, status)? {
        return Ok(refused);
    }
    let mime = if read.received_text && status == StatusCode::OK {
        "text/plain"
    } else {
        "application/json"
    };
    if !upstream::content_type(reply.headers(), mime) {
        return Err(BAD_GATEWAY);
    }
    let body = upstream::read_body(reply, read.byte_limit)
        .await
        .map_err(|_| BAD_GATEWAY)?;
    std::str::from_utf8(&body).map_err(|_| BAD_GATEWAY)?;
    receipt.bytes = body.len();
    let content_type = if mime == "text/plain" {
        "text/plain; charset=utf-8"
    } else {
        mime
    };
    let mut response = typed_response(content_type, Body::from(body), false);
    *response.status_mut() = status;
    if let Some(tag) = tag {
        response.headers_mut().insert(header::ETAG, tag);
    }
    Ok(response)
}

pub(super) fn capability_forbidden() -> Response {
    let body = Body::from(r#"{"error":{"code":"CAPABILITY_FORBIDDEN"}}"#);
    let mut response = typed_response("application/json", body, false);
    *response.status_mut() = StatusCode::FORBIDDEN;
    response
}

fn admit_status(
    route: Route,
    session: &Session,
    status: StatusCode,
) -> Result<Option<Response>, StatusCode> {
    match (status, route) {
        (StatusCode::FORBIDDEN, Route::Read(_)) => Ok(Some(capability_forbidden())),
        (status, _) if matches!(status.as_u16(), 200 | 400 | 404 | 409 | 413) => Ok(None),
        _ => Err(failure(session, status)),
    }
}

#[cfg(test)]
#[path = "page_tests.rs"]
mod tests;
