use super::*;
use checklist_domain::identity::BrowserCapability;
use checklist_store_runtime::identity::browser_protocol::{
    ReadKind, ReadPath, ReadQuery, TARGET_BYTES, strong_etag,
};
use checklist_store_runtime::identity::{BrowserBody, BrowserReadSpec, BrowserResponse};

type ReadTarget<'a> = (ReadPath<'a>, ReadQuery, BrowserCapability);

pub(super) fn routes(mut router: Router<BrowserApi>) -> Router<BrowserApi> {
    for path in super::routes::RICH_READ_PATHS {
        router = router.route(path, get(read));
    }
    router
}

async fn read(State(api): State<BrowserApi>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    match project(&api, &parts).await {
        Ok(reply) => respond(api.respond, &parts.extensions, reply),
        Err(error) => api.reject_in(&parts.extensions, error),
    }
}

async fn project(
    api: &BrowserApi,
    parts: &axum::http::request::Parts,
) -> Result<BrowserResponse, AuthError> {
    let (path, input, capability) = read_target(parts, parts.uri.path())?;
    let request = api.reader(&parts.headers)?;
    let validator = validator(&parts.headers);
    let access = api.identity.project_access();
    if let Some(project) = path.project
        && path.kind == ReadKind::Tickets
        && !["text", "filter", "ids", "facets"]
            .iter()
            .any(|k| input.has(k))
    {
        return access
            .browser_compact(request, &api.key, project, &input, validator)
            .await;
    }
    access
        .browser_rich(
            request,
            &api.key,
            BrowserReadSpec {
                path,
                query: &input,
                capability,
                validator,
                draft_readiness: api.draft_readiness,
            },
        )
        .await
}

/// The project list takes an optional continuation `cursor` (CL-592) and optional
/// `state=archived` for read-only archived projects (CL-914).
pub(super) fn project_list(uri: &axum::http::Uri) -> Result<BrowserProjection, AuthError> {
    if uri
        .path_and_query()
        .is_none_or(|target| target.as_str().len() > TARGET_BYTES)
    {
        return Err(Error::InvalidInput.into());
    }
    let query =
        ReadQuery::parse(ReadKind::Projects, uri.query()).map_err(|_| Error::InvalidInput)?;
    let cursor = query.get("cursor").map(str::to_owned);
    match query.get("state") {
        None => Ok(BrowserProjection::Projects(cursor)),
        Some("archived") => Ok(BrowserProjection::ArchivedProjects(cursor)),
        Some(_) => Err(Error::InvalidInput.into()),
    }
}

pub(super) fn read_target<'a>(
    parts: &axum::http::request::Parts,
    path: &'a str,
) -> Result<ReadTarget<'a>, AuthError> {
    if parts
        .uri
        .path_and_query()
        .is_none_or(|target| target.as_str().len() > TARGET_BYTES)
    {
        return Err(Error::InvalidInput.into());
    }
    let read = ReadPath::recognize(path).ok_or(Error::NotFound)?;
    let Some(BrowserRoute::Read(_, capability)) = BrowserRoute::recognize(&parts.method, path)
    else {
        return Err(Error::NotFound.into());
    };
    let query = ReadQuery::parse(read.kind, parts.uri.query()).map_err(|_| Error::InvalidInput)?;
    Ok((read, query, capability))
}

pub(super) fn validator(headers: &HeaderMap) -> Option<&str> {
    field(headers, header::IF_NONE_MATCH.as_str())
        .ok()
        .flatten()
        .filter(|value| strong_etag(value))
}

pub(super) fn respond(
    respond: ProjectResponse,
    extensions: &Extensions,
    reply: BrowserResponse,
) -> Response {
    let mut response = if reply.not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        match reply.body {
            BrowserBody::Json(data) => respond(extensions, &data),
            BrowserBody::Text(text) => charged_text(extensions, text),
        }
    };
    if let Some(etag) = reply.etag {
        response.headers_mut().insert(
            header::ETAG,
            HeaderValue::from_str(&etag).expect("digest tag"),
        );
    }
    harden(response)
}

struct OwnedText {
    bytes: Vec<u8>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl AsRef<[u8]> for OwnedText {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

fn charged_text(extensions: &Extensions, text: String) -> Response {
    let mut response = if let Some(budget) = extensions.get::<crate::base::framing::FrameBudget>() {
        let bytes = text.into_bytes();
        match budget.reserve(bytes.capacity().max(1)) {
            Ok(permit) => axum::body::Body::from(axum::body::Bytes::from_owner(OwnedText {
                bytes,
                _permit: permit,
            }))
            .into_response(),
            Err(error) => return error.status().into_response(),
        }
    } else {
        text.into_response()
    };
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
        .extensions_mut()
        .insert(crate::base::BoundedRawOutput);
    response
}
