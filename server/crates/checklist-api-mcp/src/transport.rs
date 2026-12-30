use super::*;
pub(super) use checklist_api::base::mcp::{
    accepts_only_sse, modern_headers, resource, sse_headers,
    wire_format::{McpResultFormat, negotiate_result_format},
};

pub fn router(mcp: McpService) -> Router {
    Router::new()
        .route("/mcp", post(exchange).delete(close))
        .with_state(mcp)
}

pub fn stream_router(mcp: McpService) -> Router {
    Router::new()
        .route("/mcp", get(legacy_stream))
        .with_state(mcp)
}

pub fn protect(mcp: McpService, router: Router) -> Router {
    router.route_layer(middleware::from_fn(move |request, next| {
        protected_exchange(mcp.clone(), request, next)
    }))
}

#[derive(Clone)]
pub(super) struct VerifiedMcp {
    pub(super) subject: Subject,
    pub(super) handle: Arc<dyn std::any::Any + Send + Sync>,
}

impl McpService {
    async fn mcp_response_authority(
        &self,
        access: &str,
        headers: &HeaderMap,
    ) -> Result<StreamAuthority, AuthError> {
        build_mcp_response_authority(self, access, headers).await
    }
}

async fn build_mcp_response_authority(
    mcp: &McpService,
    access: &str,
    headers: &HeaderMap,
) -> Result<StreamAuthority, AuthError> {
    let observation = status_request(headers);
    let identity = mcp.core.config().identity.clone();
    let expected = Arc::new(identity.mcp_response_coverage(access, observation).await?);
    let access = Arc::<str>::from(access);
    Ok(StreamAuthority::new(move || {
        let (identity, expected, access) = (identity.clone(), expected.clone(), access.clone());
        async move {
            identity
                .mcp_response_coverage(&access, observation)
                .await
                .ok()
                .as_ref()
                == Some(expected.as_ref())
        }
    }))
}

async fn protected_exchange(mcp: McpService, mut request: Request, next: Next) -> Response {
    if request.method() == axum::http::Method::POST && public_protocol(request.headers()) {
        return match resolve_entry(&mcp, request.headers(), None).await {
            Ok((_, verified)) => {
                request.extensions_mut().insert(verified);
                next.run(request).await
            }
            Err(error) => auth_status(error),
        };
    }
    match authenticate(&mcp, request.headers()).await {
        Ok(_) if request.method() != axum::http::Method::POST => {
            StatusCode::NOT_FOUND.into_response()
        }
        Ok(_) => StatusCode::BAD_REQUEST.into_response(),
        Err(error) => auth_status(error),
    }
}

fn auth_status(error: AuthError) -> Response {
    match error {
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::Unauthorized) => StatusCode::FORBIDDEN,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
    .into_response()
}

fn public_protocol(headers: &HeaderMap) -> bool {
    single(headers, "mcp-protocol-version").ok() == Some(Some(MODERN))
        && single(headers, "mcp-session-id").ok() == Some(None)
        && single(headers, "mcp-method")
            .is_ok_and(|method| !matches!(method, Some("initialize" | "notifications/initialized")))
}

fn check_mcp_bearer<'a>(mcp: &McpService, headers: &'a HeaderMap) -> Result<&'a str, AuthError> {
    if single(headers, "origin")?.is_some_and(|origin| origin != mcp.core.config().origin.as_str())
    {
        return Err(Error::Unauthorized.into());
    }
    let access = bearer(headers)?;
    if !access.starts_with("agent.access.") {
        return Err(AuthError::Unauthenticated);
    }
    Ok(access)
}

pub(super) async fn authenticate<'a>(
    mcp: &McpService,
    headers: &'a HeaderMap,
) -> Result<(&'a str, Subject), AuthError> {
    let access = check_mcp_bearer(mcp, headers)?;
    let identity = &mcp.core.config().identity;
    let subject = if status_request(headers) {
        identity.snapshot(access, Audience::Agent, true).await?.1
    } else {
        identity.authenticate(access, Audience::Agent).await?
    };
    Ok((access, subject))
}

pub(super) async fn resolve_entry<'a>(
    mcp: &McpService,
    headers: &'a HeaderMap,
    verified: Option<VerifiedMcp>,
) -> Result<(&'a str, VerifiedMcp), AuthError> {
    let access = check_mcp_bearer(mcp, headers)?;
    if let Some(verified) = verified {
        return Ok((access, verified));
    }
    let (subject, handle) = mcp
        .core
        .config()
        .identity
        .mcp_entry_handle(access, status_request(headers))
        .await?;
    Ok((access, VerifiedMcp { subject, handle }))
}

pub(super) fn entry_authority(
    mcp: &McpService,
    access: &str,
    verified: &VerifiedMcp,
) -> StreamAuthority {
    let identity = mcp.core.config().identity.access_handle();
    let handle = verified.handle.clone();
    let access = Arc::<str>::from(access);
    StreamAuthority::new(move || {
        let (identity, handle, access) = (identity.clone(), handle.clone(), access.clone());
        async move {
            identity
                .mcp_coverage_matches_handle(&access, handle.as_ref())
                .await
        }
    })
}

fn is_modern(headers: &HeaderMap) -> bool {
    single(headers, "mcp-protocol-version").ok().flatten() == Some(MODERN)
}

async fn close(State(mcp): State<McpService>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if is_modern(&parts.headers) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let result = async {
        let (_, subject) = authenticate(&mcp, &parts.headers).await?;
        mcp.sessions.check(&parts.headers, &subject, true)?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => mcp.core.reject(&parts.extensions, error),
    }
}

async fn legacy_stream(State(mcp): State<McpService>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if is_modern(&parts.headers) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let check = match async {
        let (access, subject) = authenticate(&mcp, &parts.headers).await?;
        let binding = mcp
            .sessions
            .check(&parts.headers, &subject, false)?
            .authority(mcp.sessions.clone());
        let authority = mcp.mcp_response_authority(access, &parts.headers).await?;
        Ok::<_, AuthError>(combined_authority(authority, binding))
    }
    .await
    {
        Ok(check) => check,
        Err(error) => return mcp.core.reject(&parts.extensions, error),
    };
    let sse_guard = checklist_api_registry_core::metrics::server_metrics().enter_sse_stream();
    let body = Body::from_stream(futures_util::stream::unfold(
        (check.clone(), true, sse_guard),
        |(check, first, guard)| async move {
            if !first {
                tokio::time::sleep(checklist_api::activity::HEARTBEAT).await;
            }
            let allowed = tokio::time::timeout(checklist_api::activity::SEND_BUDGET, check.check())
                .await
                .ok()?;
            allowed.then_some((
                Ok::<_, std::convert::Infallible>(Bytes::from_static(b": heartbeat\n\n")),
                (check, false, guard),
            ))
        },
    ));
    let mut response = Response::new(body);
    response.extensions_mut().insert(check);
    sse_headers(&mut response);
    response
}

pub(super) fn initialize(
    mcp: &McpService,
    ext: &Extensions,
    headers: &HeaderMap,
    subject: &Subject,
    id: Option<Value>,
    params: &Value,
) -> Response {
    let Some(id) = id else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let protocol = params["protocolVersion"]
        .as_str()
        .and_then(|requested| LEGACY.iter().copied().find(|value| *value == requested));
    let Some(protocol) = protocol.filter(|_| single(headers, "mcp-session-id").ok() == Some(None))
    else {
        return rpc_error(
            &mcp.core,
            ext,
            Some(id),
            -32602,
            "Unsupported protocol version",
            StatusCode::BAD_REQUEST,
        );
    };
    let Ok(binding) = mcp.sessions.open(subject, protocol) else {
        return mcp.core.fail(
            ext,
            StatusCode::TOO_MANY_REQUESTS,
            "MCP_SESSIONS_BUSY",
            json!({}),
        );
    };
    let mut response = mcp.core.json(ext, &json!({
        "jsonrpc":"2.0","id":id,"result":{
            "protocolVersion":protocol, "serverInfo":{"name":"Checklist","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"tools":{},"resources":{}},
        }
    }), StatusCode::OK);
    response.headers_mut().insert(
        "mcp-session-id",
        HeaderValue::from_str(&binding.id.to_string()).expect("UUID header"),
    );
    protect_response(&mut response, binding.authority(mcp.sessions.clone()));
    response
}

pub(super) fn rpc_error(
    core: &RegistryCore,
    ext: &Extensions,
    id: Option<Value>,
    code: i32,
    message: &'static str,
    status: StatusCode,
) -> Response {
    core.json(
        ext,
        &json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
        status,
    )
}

pub(super) fn invalid_request(core: &RegistryCore, ext: &Extensions) -> Response {
    rpc_error(
        core,
        ext,
        None,
        -32600,
        "Invalid request",
        StatusCode::BAD_REQUEST,
    )
}

pub(super) fn request_version<'a>(
    core: &RegistryCore,
    ext: &Extensions,
    headers: &'a HeaderMap,
    query: bool,
) -> Result<Option<&'a str>, Response> {
    let invalid = || invalid_request(core, ext);
    let json_ct = single(headers, "content-type")
        .ok()
        .flatten()
        .and_then(|v| v.split(';').next())
        .map(str::trim)
        == Some("application/json");
    if query || !json_ct {
        return Err(invalid());
    }
    match single(headers, "mcp-protocol-version") {
        Ok(version) if version.is_none_or(|value| value == MODERN || LEGACY.contains(&value)) => {
            Ok(version)
        }
        _ => Err(invalid()),
    }
}
