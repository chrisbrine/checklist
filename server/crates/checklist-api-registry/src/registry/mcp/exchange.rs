use super::*;
use checklist_api::base::limits::{
    McpInput, McpInputError, ORDINARY_FRAME_BYTES, mcp_tool_body_limit, read_mcp_body,
};

struct Exchange<'a> {
    registry: &'a Registry,
    ext: &'a Extensions,
    headers: &'a HeaderMap,
    access: &'a str,
    subject: &'a Subject,
}

pub(super) async fn exchange(State(registry): State<Registry>, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    let verified = parts.extensions.remove::<VerifiedMcp>();
    let (ext, headers) = (&parts.extensions, &parts.headers);
    let (access, verified) = match resolve_entry(&registry, headers, verified).await {
        Ok(result) => result,
        Err(error) => return registry.reject(ext, error),
    };
    let version = match request_version(&registry, ext, headers, parts.uri.query().is_some()) {
        Ok(version) => version,
        Err(response) => return response,
    };
    let input = match read_body(&registry, ext, headers, body).await {
        Ok(input) => input,
        Err(response) => return response,
    };
    let authority = entry_authority(&registry, access, &verified);
    let scope = Exchange {
        registry: &registry,
        ext,
        headers,
        access,
        subject: &verified.subject,
    };
    let mut response = registry
        .0
        .config
        .identity
        .scope_mcp_handle(access, &verified.handle, scope.handle(version, &input))
        .await;
    protect_response(&mut response, authority);
    response
}

async fn read_body(
    registry: &Registry,
    ext: &Extensions,
    headers: &HeaderMap,
    body: Body,
) -> Result<McpInput, Response> {
    let limit = single(headers, "mcp-name")
        .ok()
        .flatten()
        .map_or(ORDINARY_FRAME_BYTES, mcp_tool_body_limit);
    read_mcp_body(body, limit, parse_mcp_json)
        .await
        .map_err(|error| match error {
            McpInputError::TooLarge => registry.fail(
                ext,
                StatusCode::PAYLOAD_TOO_LARGE,
                "PAYLOAD_TOO_LARGE",
                json!({}),
            ),
            McpInputError::InvalidJson => rpc_error(
                registry,
                ext,
                None,
                -32700,
                "Invalid JSON",
                StatusCode::BAD_REQUEST,
            ),
        })
}

fn parse_mcp_json(raw: &[u8]) -> Option<Value> {
    serde_json::from_slice::<checklist_api::identity::StrictJson>(raw)
        .ok()
        .map(|json| json.0)
}

impl Exchange<'_> {
    fn bad_params(&self, id: Option<Value>, message: &'static str) -> Response {
        rpc_error(
            self.registry,
            self.ext,
            id,
            -32602,
            message,
            StatusCode::BAD_REQUEST,
        )
    }

    async fn handle(&self, version: Option<&str>, input: &McpInput) -> Response {
        let invalid = || invalid_request(self.registry, self.ext);
        let Ok(rpc) = serde_json::from_slice::<Rpc<'_>>(&input.bytes) else {
            return invalid();
        };
        if rpc.jsonrpc != "2.0" || !valid_rpc_id(rpc.id.as_ref()) {
            return invalid();
        }
        let raw = rpc.params.map_or("{}", RawValue::get);
        let empty = json!({});
        let params = rpc.params.map_or(&empty, |_| &input.request["params"]);
        if !params.is_object() {
            return self.bad_params(rpc.id, "Invalid params");
        }
        let legacy = if version == Some(MODERN) {
            if !modern_headers(self.headers, rpc.method, params) {
                return self.bad_params(rpc.id, "Invalid protocol headers");
            }
            None
        } else if rpc.method == "initialize" {
            return initialize(
                self.registry,
                self.ext,
                self.headers,
                self.subject,
                rpc.id,
                params,
            );
        } else {
            match self.registry.0.mcp.check(self.headers, self.subject, false) {
                Ok(binding) => Some(binding),
                Err(error) => return self.registry.reject(self.ext, error.into()),
            }
        };
        let Some(id) = rpc.id else {
            return StatusCode::ACCEPTED.into_response();
        };
        let mut response = self.dispatch(id, rpc.method, params, raw).await;
        if let Some(legacy) = legacy {
            protect_response(&mut response, legacy.authority(self.registry.clone()));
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
        if params.get("cursor").is_some() {
            return Err(self.bad_params(Some(id.clone()), "Invalid cursor"));
        }
        self.registry
            .catalog(self.access)
            .await
            .map_err(|error| self.registry.reject(self.ext, error))
    }

    async fn invoke_tool(
        &self,
        id: &Value,
        params: &Value,
        raw: &str,
        only_sse: bool,
        output: &mut ToolOutput,
    ) -> Result<Value, Response> {
        let Some(name) = params["name"].as_str() else {
            return Err(self.bad_params(Some(id.clone()), "Invalid tool name"));
        };
        // Empty data accounts for both nested MCP envelopes and the
        // quoted text copy. The store charges the data as it reads rows.
        let inbox_budget = InboxBudget {
            bytes: super::super::BOUNDED_RAW_BYTES
                .saturating_sub(rpc_result(id, &raw_tool_result(""), only_sse).len()),
            include_text_copy: true,
        };
        let call = ToolCall {
            name,
            params,
            raw,
            inbox_budget,
            transport: self.ext.get(),
        };
        let identity = &self.registry.0.config.identity;
        let result = self.registry.call_tool(self.access, call, output).await;
        // CL-410 refreshes structured replies on replay. Raw handlers pass null here.
        let wait = name != "service_info";
        Ok(identity
            .with_pending_notes(self.access, &params["arguments"], result, wait)
            .await)
    }

    async fn list_resources(&self) -> Result<Value, Response> {
        let identity = &self.registry.0.config.identity;
        let tools = identity
            .agent_has_action(self.access, worker_read("project_list"))
            .await;
        let mut resources = vec![resource(STATUS_URI, "Checklist connection status")];
        match tools {
            Ok(true) => resources.push(resource(PROJECTS_URI, "Checklist projects")),
            Ok(false) => (),
            Err(error) => return Err(self.registry.reject(self.ext, error)),
        }
        Ok(json!({"resources":resources}))
    }

    async fn read_resource(&self, id: &Value, params: &Value) -> Result<Value, Response> {
        let data = match params["uri"].as_str() {
            Some(STATUS_URI) => self.registry.service_info(Some(self.access), None).await,
            Some(PROJECTS_URI) => {
                self.registry
                    .read_named(self.access, "project_list", &json!({}))
                    .await
            }
            _ => return Err(self.bad_params(Some(id.clone()), "Unknown resource URI")),
        };
        match data {
            Ok(data) => Ok(
                json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":data.to_string()}]}),
            ),
            Err(error) => Err(self.registry.refused_read(self.ext, error)),
        }
    }
}

#[cfg(test)]
mod review_size_tests {
    use super::*;
    use checklist_api::base::limits::{command_decode_budget, decoded_json_charge};

    #[test]
    fn mcp_uses_the_review_frame_limit_for_review_payloads() {
        for name in ["review_record", "review_draft_save", "batch_review_record"] {
            assert_eq!(mcp_tool_body_limit(name), ORDINARY_FRAME_BYTES);
        }
        assert_eq!(mcp_tool_body_limit("work_submit"), 1024 * 1024);
        assert_eq!(
            mcp_tool_body_limit("message_send"),
            2 * 1024 * 1024 + 4 * 1024
        );
    }

    #[test]
    fn small_structured_reviews_get_the_same_budget_as_large_reviews() {
        let check = serde_json::json!({"result": "pass", "observations": vec![0; 100]});
        let bytes = serde_json::to_vec(&vec![check; 400]).unwrap();
        assert!(bytes.len() < 1024 * 1024);
        assert!(
            decoded_json_charge(
                &bytes,
                command_decode_budget(mcp_tool_body_limit("review_record"))
            )
            .is_ok()
        );
        assert!(
            decoded_json_charge(
                &bytes,
                command_decode_budget(mcp_tool_body_limit("work_submit"))
            )
            .is_err()
        );
    }
}

#[cfg(test)]
#[tokio::test]
async fn json_number_rpc_ids_admit_negative_zero_as_integer_zero() {
    type NumberCase<'a> = (String, bool, Option<&'a str>, bool, Option<&'a str>);
    let fixture = include_str!("../../../../checklist-api-base/tests/fixtures/json-numbers.json");
    let cases: Vec<NumberCase<'_>> = serde_json::from_str(fixture).unwrap();
    for (token, finite, _, integer_id, _) in cases {
        let input = format!(r#"{{"jsonrpc":"2.0","id":{token},"method":"ping"}}"#);
        let admission =
            read_mcp_body(Body::from(input), ORDINARY_FRAME_BYTES, parse_mcp_json).await;
        assert_eq!(admission.is_ok(), finite, "{token}");
        let bytes = match admission {
            Ok(input) => input.bytes,
            Err(McpInputError::InvalidJson) => continue,
            Err(McpInputError::TooLarge) => panic!("unexpected size refusal for {token}"),
        };
        assert_numeric_rpc_id(&bytes, &token, integer_id);
    }
}

#[cfg(test)]
fn assert_numeric_rpc_id(bytes: &[u8], token: &str, integer_id: bool) {
    let rpc: Rpc<'_> = serde_json::from_slice(bytes).unwrap();
    let id = rpc.id.as_ref();
    assert_eq!(valid_rpc_id(id), integer_id, "{token}");
    if token == "-0" {
        assert_eq!(id.and_then(Value::as_i64), Some(0));
    }
}
