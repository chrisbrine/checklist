use super::*;
use checklist_store_runtime::identity::browser_protocol::{
    ReadKind, ReadPath, ReadQuery, TARGET_BYTES, strong_etag,
};
use checklist_store_runtime::identity::{BrowserBody, BrowserReadSpec, BrowserResponse};

pub(super) fn routes(mut router: Router<BrowserApi>) -> Router<BrowserApi> {
    for path in [
        "/v1/tickets",
        "/v1/projects/{p}",
        "/v1/projects/{p}/tickets",
        "/v1/projects/{p}/triages",
        "/v1/projects/{p}/epics",
        "/v1/projects/{p}/policy",
        "/v1/projects/{p}/taxonomy",
        "/v1/projects/{p}/tickets/{t}",
        "/v1/projects/{p}/tickets/{t}/attempts",
        "/v1/projects/{p}/tickets/{t}/review",
        "/v1/projects/{p}/tickets/{t}/relations",
        "/v1/projects/{p}/tickets/{t}/attachments",
        "/v1/projects/{p}/history",
        "/v1/workspace",
        "/v1/projects/{p}/requests/{r}",
        "/v1/agents",
        "/v1/agents/roster",
        "/v1/agents/{s}/received",
    ] {
        router = router.route(path, get(read));
    }
    router
}

async fn read(State(api): State<BrowserApi>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    match project(&api, &parts).await {
        Ok(reply) => respond(&api, &parts.extensions, reply),
        Err(error) => reject(error),
    }
}

async fn project(
    api: &BrowserApi,
    parts: &axum::http::request::Parts,
) -> Result<BrowserResponse, AuthError> {
    if parts
        .uri
        .path_and_query()
        .is_none_or(|target| target.as_str().len() > TARGET_BYTES)
    {
        return Err(Error::InvalidInput.into());
    }
    let path = ReadPath::recognize(parts.uri.path()).ok_or(Error::NotFound)?;
    let Some(BrowserRoute::Read(_, capability)) =
        BrowserRoute::recognize(&parts.method, parts.uri.path())
    else {
        return Err(Error::NotFound.into());
    };
    let input = ReadQuery::parse(path.kind, parts.uri.query()).map_err(|_| Error::InvalidInput)?;
    let request = api.reader(&parts.headers)?;
    let validator = field(&parts.headers, header::IF_NONE_MATCH.as_str())
        .ok()
        .flatten()
        .filter(|value| strong_etag(value));
    let access = api.identity.project_access();
    if let Some(project) = path.project
        && path.kind == ReadKind::Tickets
        && !input.has("text")
        && !input.has("filter")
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

fn respond(api: &BrowserApi, extensions: &Extensions, reply: BrowserResponse) -> Response {
    let mut response = if reply.not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        match reply.body {
            BrowserBody::Json(data) => (api.respond)(extensions, &data),
            BrowserBody::Text(text) => {
                let mut response = text.into_response();
                response
                    .extensions_mut()
                    .insert(crate::base::BoundedRawOutput);
                response
            }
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
