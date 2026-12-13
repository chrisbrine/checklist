use super::*;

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

async fn protected_exchange(registry: Registry, request: Request, next: Next) -> Response {
    match authenticate(&registry, request.headers()).await {
        Ok(_) if request.method() != axum::http::Method::POST => {
            StatusCode::NOT_FOUND.into_response()
        }
        Ok(_) if public_protocol(request.headers()) => next.run(request).await,
        Ok(_) | Err(AuthError::Store(Error::InvalidInput)) => {
            StatusCode::BAD_REQUEST.into_response()
        }
        Err(AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED.into_response(),
        Err(AuthError::Store(Error::Unauthorized)) => StatusCode::FORBIDDEN.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

fn public_protocol(headers: &HeaderMap) -> bool {
    single(headers, "mcp-protocol-version").ok() == Some(Some(MODERN))
        && single(headers, "mcp-session-id").ok() == Some(None)
        && single(headers, "mcp-method")
            .is_ok_and(|method| !matches!(method, Some("initialize" | "notifications/initialized")))
}

pub(super) async fn authenticate<'a>(
    registry: &Registry,
    headers: &'a HeaderMap,
) -> Result<(&'a str, Subject), AuthError> {
    if single(headers, "origin")?.is_some_and(|origin| origin != registry.0.config.origin.as_str())
    {
        return Err(Error::Unauthorized.into());
    }
    let access = bearer(headers)?;
    if !access.starts_with("agent.access.") {
        return Err(AuthError::Unauthenticated);
    }
    let identity = &registry.0.config.identity;
    let subject = if status_request(headers) {
        identity.snapshot(access, Audience::Agent, true).await?.1
    } else {
        identity.authenticate(access, Audience::Agent).await?
    };
    Ok((access, subject))
}

async fn close(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    if single(&parts.headers, "mcp-protocol-version")
        .ok()
        .flatten()
        == Some(MODERN)
    {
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
    if single(&parts.headers, "mcp-protocol-version")
        .ok()
        .flatten()
        == Some(MODERN)
    {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let (access, subject) = match authenticate(&registry, &parts.headers).await {
        Ok(value) => value,
        Err(error) => return registry.reject(&parts.extensions, error),
    };
    let binding = match registry.0.mcp.check(&parts.headers, &subject, false) {
        Ok(binding) => binding.authority(registry.clone()),
        Err(error) => return registry.reject(&parts.extensions, error.into()),
    };
    let authority = match registry
        .mcp_response_authority(access, &parts.headers)
        .await
    {
        Ok(authority) => authority,
        Err(error) => return registry.reject(&parts.extensions, error),
    };
    let check = combined_authority(authority, binding);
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

pub(super) fn accepts_only_sse(headers: &HeaderMap) -> bool {
    let accepts: Vec<&str> = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|kind| kind.split(';').next())
        .map(str::trim)
        .collect();
    accepts.contains(&"text/event-stream")
        && !accepts.contains(&"application/json")
        && !accepts.contains(&"*/*")
}

pub(super) fn modern_headers(headers: &HeaderMap, method: &str, params: &Value) -> bool {
    if single(headers, "mcp-session-id").ok() != Some(None)
        || single(headers, "mcp-method").ok().flatten() != Some(method)
        || params["_meta"]["io.modelcontextprotocol/protocolVersion"] != MODERN
    {
        return false;
    }
    let expected = match method {
        "tools/call" => params["name"].as_str(),
        "resources/read" => params["uri"].as_str(),
        _ => None,
    };
    single(headers, "mcp-name").is_ok_and(|actual| actual == expected)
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

pub(super) fn resource(uri: &str, name: &str) -> Value {
    json!({"uri":uri,"name":name,"mimeType":"application/json"})
}

pub(super) fn sse_headers(response: &mut Response) {
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    no_store(response);
}
