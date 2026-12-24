use super::*;
pub(super) use checklist_api::base::mcp::{
    accepts_only_sse, modern_headers, resource, sse_headers,
    wire_format::{McpResultFormat, negotiate_result_format},
};

pub(in crate::registry) fn router(registry: Registry) -> Router {
    Router::new()
        .route("/mcp", post(exchange).delete(close))
        .with_state(registry)
}

pub(in crate::registry) fn stream_router(registry: Registry) -> Router {
    Router::new()
        .route("/mcp", get(legacy_stream))
        .with_state(registry)
}

pub(in crate::registry) fn protect(registry: Registry, router: Router) -> Router {
    router.route_layer(middleware::from_fn(move |request, next| {
        protected_exchange(registry.clone(), request, next)
    }))
}

#[derive(Clone)]
pub(super) struct VerifiedMcp {
    pub(super) subject: Subject,
    pub(super) handle: std::sync::Arc<dyn std::any::Any + Send + Sync>,
}

async fn protected_exchange(registry: Registry, mut request: Request, next: Next) -> Response {
    if request.method() == axum::http::Method::POST && public_protocol(request.headers()) {
        return match resolve_entry(&registry, request.headers(), None).await {
            Ok((_, verified)) => {
                request.extensions_mut().insert(verified);
                next.run(request).await
            }
            Err(error) => auth_status(error),
        };
    }
    match authenticate(&registry, request.headers()).await {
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

fn check_mcp_bearer<'a>(registry: &Registry, headers: &'a HeaderMap) -> Result<&'a str, AuthError> {
    if single(headers, "origin")?.is_some_and(|origin| origin != registry.0.config.origin.as_str())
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
    registry: &Registry,
    headers: &'a HeaderMap,
) -> Result<(&'a str, Subject), AuthError> {
    let access = check_mcp_bearer(registry, headers)?;
    let identity = &registry.0.config.identity;
    let subject = if status_request(headers) {
        identity.snapshot(access, Audience::Agent, true).await?.1
    } else {
        identity.authenticate(access, Audience::Agent).await?
    };
    Ok((access, subject))
}

pub(super) async fn resolve_entry<'a>(
    registry: &Registry,
    headers: &'a HeaderMap,
    verified: Option<VerifiedMcp>,
) -> Result<(&'a str, VerifiedMcp), AuthError> {
    let access = check_mcp_bearer(registry, headers)?;
    if let Some(verified) = verified {
        return Ok((access, verified));
    }
    let (subject, handle) = registry
        .0
        .config
        .identity
        .mcp_entry_handle(access, status_request(headers))
        .await?;
    Ok((access, VerifiedMcp { subject, handle }))
}

pub(super) fn entry_authority(
    registry: &Registry,
    access: &str,
    verified: &VerifiedMcp,
) -> StreamAuthority {
    let identity = registry.0.config.identity.access_handle();
    let handle = verified.handle.clone();
    let access = std::sync::Arc::<str>::from(access);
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

async fn close(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if is_modern(&parts.headers) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let result = async {
        let (_, subject) = authenticate(&registry, &parts.headers).await?;
        registry.0.mcp.check(&parts.headers, &subject, true)?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => registry.reject(&parts.extensions, error),
    }
}

async fn legacy_stream(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if is_modern(&parts.headers) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let check = match async {
        let (access, subject) = authenticate(&registry, &parts.headers).await?;
        let binding = registry
            .0
            .mcp
            .check(&parts.headers, &subject, false)?
            .authority(registry.clone());
        let authority = registry
            .mcp_response_authority(access, &parts.headers)
            .await?;
        Ok::<_, AuthError>(combined_authority(authority, binding))
    }
    .await
    {
        Ok(check) => check,
        Err(error) => return registry.reject(&parts.extensions, error),
    };
    let body = Body::from_stream(futures_util::stream::unfold(
        (check.clone(), true),
        |(check, first)| async move {
            if !first {
                tokio::time::sleep(checklist_api::activity::HEARTBEAT).await;
            }
            let allowed = tokio::time::timeout(checklist_api::activity::SEND_BUDGET, check.check())
                .await
                .ok()?;
            allowed.then_some((
                Ok::<_, std::convert::Infallible>(Bytes::from_static(b": heartbeat\n\n")),
                (check, false),
            ))
        },
    ));
    let mut response = Response::new(body);
    response.extensions_mut().insert(check);
    sse_headers(&mut response);
    response
}

pub(super) fn initialize(
    registry: &Registry,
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
            registry,
            ext,
            Some(id),
            -32602,
            "Unsupported protocol version",
            StatusCode::BAD_REQUEST,
        );
    };
    let Ok(binding) = registry.0.mcp.open(subject, protocol) else {
        return registry.fail(
            ext,
            StatusCode::TOO_MANY_REQUESTS,
            "MCP_SESSIONS_BUSY",
            json!({}),
        );
    };
    let mut response = registry.json(ext, &json!({
        "jsonrpc":"2.0","id":id,"result":{
            "protocolVersion":protocol, "serverInfo":{"name":"Checklist","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"tools":{},"resources":{}},
        }
    }), StatusCode::OK);
    response.headers_mut().insert(
        "mcp-session-id",
        HeaderValue::from_str(&binding.id.to_string()).expect("UUID header"),
    );
    protect_response(&mut response, binding.authority(registry.clone()));
    response
}

pub(super) fn rpc_error(
    registry: &Registry,
    ext: &Extensions,
    id: Option<Value>,
    code: i32,
    message: &'static str,
    status: StatusCode,
) -> Response {
    registry.json(
        ext,
        &json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
        status,
    )
}

pub(super) fn invalid_request(registry: &Registry, ext: &Extensions) -> Response {
    rpc_error(
        registry,
        ext,
        None,
        -32600,
        "Invalid request",
        StatusCode::BAD_REQUEST,
    )
}

pub(super) fn request_version<'a>(
    registry: &Registry,
    ext: &Extensions,
    headers: &'a HeaderMap,
    query: bool,
) -> Result<Option<&'a str>, Response> {
    let invalid = || invalid_request(registry, ext);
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
