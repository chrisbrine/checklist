use super::*;

struct Exchange<'a> {
    registry: &'a Registry,
    ext: &'a Extensions,
    headers: &'a HeaderMap,
    access: &'a str,
    subject: &'a Subject,
}

pub(super) async fn exchange(State(registry): State<Registry>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let ext = &parts.extensions;
    let headers = &parts.headers;
    let (access, subject) = match authenticate(&registry, headers).await {
        Ok(result) => result,
        Err(error) => return registry.reject(ext, error),
    };
    let version = match request_version(&registry, ext, headers, parts.uri.query().is_some()) {
        Ok(version) => version,
        Err(response) => return response,
    };
    let bytes = match read_body(&registry, ext, headers, body).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let authority = match registry.mcp_response_authority(access).await {
        Ok(authority) => authority,
        Err(error) => return registry.reject(ext, error),
    };
    let mut response = Exchange {
        registry: &registry,
        ext,
        headers,
        access,
        subject: &subject,
    }
    .handle(version, &bytes)
    .await;
    protect_response(&mut response, authority);
    response
}

fn request_version<'a>(
    registry: &Registry,
    ext: &Extensions,
    headers: &'a HeaderMap,
    query: bool,
) -> Result<Option<&'a str>, Response> {
    let invalid = || invalid_request(registry, ext);
    if query
        || single(headers, "content-type")
            .ok()
            .flatten()
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            != Some("application/json")
    {
        return Err(invalid());
    }
    match single(headers, "mcp-protocol-version") {
        Ok(version) if version.is_none_or(|value| value == MODERN || LEGACY.contains(&value)) => {
            Ok(version)
        }
        _ => Err(invalid()),
    }
}

async fn read_body(
    registry: &Registry,
    ext: &Extensions,
    headers: &HeaderMap,
    body: Body,
) -> Result<Bytes, Response> {
    let limit = if single(headers, "mcp-name").ok().flatten() == Some("message_send") {
        516 * 1024
    } else {
        256 * 1024
    };
    let Ok(bytes) = to_bytes(body, limit).await else {
        return Err(registry.fail(
            ext,
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            json!({}),
        ));
    };
    if checklist_api::base::limits::decoded_json_charge(&bytes, 2 * 1024 * 1024).is_err() {
        return Err(registry.fail(
            ext,
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            json!({}),
        ));
    }
    if serde_json::from_slice::<checklist_api::identity::StrictJson>(&bytes).is_err() {
        return Err(rpc_error(
            registry,
            ext,
            None,
            -32700,
            "Invalid JSON",
            StatusCode::BAD_REQUEST,
        ));
    }
    Ok(bytes)
}

impl Exchange<'_> {
    async fn handle(&self, version: Option<&str>, bytes: &[u8]) -> Response {
        let Self {
            registry,
            ext,
            headers,
            access: _,
            subject,
        } = *self;
        let invalid = || invalid_request(registry, ext);
        let Ok(rpc) = serde_json::from_slice::<Rpc<'_>>(bytes) else {
            return invalid();
        };
        let valid_id = rpc
            .id
            .as_ref()
            .is_none_or(|id| id.is_string() || id.is_i64() || id.is_u64());
        if rpc.jsonrpc != "2.0" || !valid_id {
            return invalid();
        }
        let raw = rpc.params.map_or("{}", RawValue::get);
        let Ok(params) = serde_json::from_str::<Map<String, Value>>(raw) else {
            return rpc_error(
                registry,
                ext,
                rpc.id,
                -32602,
                "Invalid params",
                StatusCode::BAD_REQUEST,
            );
        };
        let params = Value::Object(params);
        let legacy = if version == Some(MODERN) {
            if !modern_headers(headers, rpc.method, &params) {
                return rpc_error(
                    registry,
                    ext,
                    rpc.id,
                    -32602,
                    "Invalid protocol headers",
                    StatusCode::BAD_REQUEST,
                );
            }
            None
        } else if rpc.method == "initialize" {
            return initialize(registry, ext, headers, subject, rpc.id, &params);
        } else {
            match registry.0.mcp.check(headers, subject, false) {
                Ok(binding) => Some(binding),
                Err(error) => return registry.reject(ext, error.into()),
            }
        };
        let Some(id) = rpc.id else {
            return StatusCode::ACCEPTED.into_response();
        };
        let mut response = self.dispatch(id, rpc.method, &params, raw).await;
        if let Some(legacy) = legacy {
            protect_response(&mut response, legacy.authority(registry.clone()));
        }
        response
    }

    async fn dispatch(&self, id: Value, method: &str, params: &Value, raw: &str) -> Response {
        let sse = accepts_only_sse(self.headers);
        let mut output = ToolOutput::default();
        let result = match method {
            "ping" => Ok(json!({})),
            "tools/list" => self.list_tools(&id, params).await,
            "tools/call" => self.invoke_tool(&id, params, raw, sse, &mut output).await,
            "resources/list" => self.list_resources().await,
            "resources/read" => self.read_resource(&id, params).await,
            _ => Err(rpc_error(
                self.registry,
                self.ext,
                Some(id.clone()),
                -32601,
                "Method not found",
                StatusCode::OK,
            )),
        };
        match result {
            Ok(result) => self
                .registry
                .render_result(self.ext, &id, sse, result, output),
            Err(response) => response,
        }
    }

    async fn list_tools(&self, id: &Value, params: &Value) -> Result<Value, Response> {
        let Self {
            registry,
            ext,
            access,
            ..
        } = *self;
        if params.get("cursor").is_some() {
            return Err(rpc_error(
                registry,
                ext,
                Some(id.clone()),
                -32602,
                "Invalid cursor",
                StatusCode::BAD_REQUEST,
            ));
        }
        match registry.catalog(access).await {
            Ok(tools) => Ok(json!({"tools":tools})),
            Err(error) => Err(registry.reject(ext, error)),
        }
    }

    async fn invoke_tool(
        &self,
        id: &Value,
        params: &Value,
        raw: &str,
        only_sse: bool,
        output: &mut ToolOutput,
    ) -> Result<Value, Response> {
        let Self {
            registry,
            ext,
            access,
            ..
        } = *self;
        let Some(name) = params["name"].as_str() else {
            return Err(rpc_error(
                registry,
                ext,
                Some(id.clone()),
                -32602,
                "Invalid tool name",
                StatusCode::BAD_REQUEST,
            ));
        };
        // Empty data accounts for both nested MCP envelopes and the
        // quoted text copy. The store charges the data as it reads rows.
        let inbox_budget = InboxBudget {
            bytes: super::super::BOUNDED_RAW_BYTES
                .saturating_sub(rpc_result(id, &raw_tool_result(""), only_sse).len()),
            include_text_copy: true,
        };
        Ok(registry
            .call_tool(
                access,
                ToolCall {
                    name,
                    params,
                    raw,
                    inbox_budget,
                    transport: ext.get(),
                },
                output,
            )
            .await)
    }

    async fn list_resources(&self) -> Result<Value, Response> {
        let Self {
            registry,
            ext,
            access,
            ..
        } = *self;
        let tools = registry
            .0
            .config
            .identity
            .agent_has_action(access, worker_read("project_list"))
            .await;
        let mut resources = vec![resource(STATUS_URI, "Checklist connection status")];
        match tools {
            Ok(true) => resources.push(resource(PROJECTS_URI, "Checklist projects")),
            Ok(false) => (),
            Err(error) => return Err(registry.reject(ext, error)),
        }
        Ok(json!({"resources":resources}))
    }

    async fn read_resource(&self, id: &Value, params: &Value) -> Result<Value, Response> {
        let Self {
            registry,
            ext,
            access,
            ..
        } = *self;
        let data = match params["uri"].as_str() {
            Some(STATUS_URI) => registry.service_info().await.map_err(ReadError::from),
            Some(PROJECTS_URI) => {
                registry
                    .read_named(access, "project_list", &json!({}))
                    .await
            }
            _ => {
                return Err(rpc_error(
                    registry,
                    ext,
                    Some(id.clone()),
                    -32602,
                    "Unknown resource URI",
                    StatusCode::BAD_REQUEST,
                ));
            }
        };
        match data {
            Ok(data) => Ok(
                json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":data.to_string()}]}),
            ),
            Err(error) => Err(registry.refused_read(ext, error)),
        }
    }
}

fn invalid_request(registry: &Registry, ext: &Extensions) -> Response {
    rpc_error(
        registry,
        ext,
        None,
        -32600,
        "Invalid request",
        StatusCode::BAD_REQUEST,
    )
}
