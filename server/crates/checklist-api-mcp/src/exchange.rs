use super::*;
use checklist_api::base::limits::{
    McpEnvelopeFields, McpInput, McpInputError, ORDINARY_FRAME_BYTES, mcp_inbox_budget,
    mcp_tool_body_limit, read_mcp_body,
};

struct Exchange<'a> {
    mcp: &'a McpService,
    ext: &'a Extensions,
    headers: &'a HeaderMap,
    access: &'a str,
    subject: &'a Subject,
    format: McpResultFormat,
}

pub(super) async fn exchange(State(mcp): State<McpService>, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    let verified = parts.extensions.remove::<VerifiedMcp>();
    let (ext, headers) = (&parts.extensions, &parts.headers);
    let (access, verified) = match resolve_entry(&mcp, headers, verified).await {
        Ok(result) => result,
        Err(error) => return mcp.core.reject(ext, error),
    };
    let version = match request_version(&mcp.core, ext, headers, parts.uri.query().is_some()) {
        Ok(version) => version,
        Err(response) => return response,
    };
    let Some(format) = negotiate_result_format(headers, version == Some(MODERN)) else {
        return invalid_request(&mcp.core, ext);
    };
    let scope = Exchange {
        mcp: &mcp,
        ext,
        headers,
        access,
        subject: &verified.subject,
        format,
    };
    let limit = single(headers, "mcp-name")
        .ok()
        .flatten()
        .map_or(ORDINARY_FRAME_BYTES, mcp_tool_body_limit);
    let input = match read_mcp_body(body, limit).await {
        Ok(input) => input,
        Err(error) => return scope.input_error(error),
    };
    let authority = entry_authority(&mcp, access, &verified);
    let identity = &mcp.core.config().identity;
    let handle: futures_util::future::BoxFuture<'_, Response> =
        Box::pin(scope.handle(version, &input));
    let mut response = identity
        .scope_mcp_handle(access, &verified.handle, handle)
        .await;
    protect_response(&mut response, authority);
    response
}

fn inspect_rpc<'a, 'r>(rpc: &'r Rpc<'a>) -> McpEnvelopeFields<'a, 'r> {
    (rpc.method, rpc.id.as_ref(), rpc.params.map(RawValue::get))
}

fn parse_mcp_rpc(input: &McpInput) -> Result<Option<(Rpc<'_>, Value)>, McpInputError> {
    use checklist_api_base::StrictJson;
    input.parse_mcp(
        |text| serde_json::from_str::<Rpc<'_>>(text).ok(),
        inspect_rpc,
        |text| {
            serde_json::from_str::<StrictJson>(text)
                .ok()
                .map(|json| json.0)
        },
    )
}

impl Exchange<'_> {
    fn rpc_error(
        &self,
        id: Option<Value>,
        code: i32,
        message: &'static str,
        status: StatusCode,
    ) -> Response {
        rpc_error(&self.mcp.core, self.ext, id, code, message, status)
    }

    fn bad_params(&self, id: Option<Value>, message: &'static str) -> Response {
        self.rpc_error(id, -32602, message, StatusCode::BAD_REQUEST)
    }

    fn input_error(&self, error: McpInputError) -> Response {
        match error {
            McpInputError::TooLarge => self.mcp.core.fail(
                self.ext,
                StatusCode::PAYLOAD_TOO_LARGE,
                "PAYLOAD_TOO_LARGE",
                json!({}),
            ),
            McpInputError::InvalidJson => {
                self.rpc_error(None, -32700, "Invalid JSON", StatusCode::BAD_REQUEST)
            }
        }
    }

    async fn handle(&self, version: Option<&str>, input: &McpInput) -> Response {
        let invalid = || invalid_request(&self.mcp.core, self.ext);
        let (rpc, params) = match parse_mcp_rpc(input) {
            Ok(Some(parsed)) => parsed,
            Ok(None) => return invalid(),
            Err(error) => return self.input_error(error),
        };
        if rpc.jsonrpc != "2.0" || !valid_rpc_id(rpc.id.as_ref()) {
            return invalid();
        }
        let raw = rpc.params.map_or("{}", RawValue::get);
        if !params.is_object() {
            return self.bad_params(rpc.id, "Invalid params");
        }
        let legacy = if version == Some(MODERN) {
            if !modern_headers(self.headers, rpc.method, &params) {
                return self.bad_params(rpc.id, "Invalid protocol headers");
            }
            None
        } else if rpc.method == "initialize" {
            return initialize(
                self.mcp,
                self.ext,
                self.headers,
                self.subject,
                rpc.id,
                &params,
            );
        } else {
            match self.mcp.sessions.check(self.headers, self.subject, false) {
                Ok(binding) => Some(binding),
                Err(error) => return self.mcp.core.reject(self.ext, error.into()),
            }
        };
        let Some(id) = rpc.id else {
            return StatusCode::ACCEPTED.into_response();
        };
        let mut response = self.dispatch(id, rpc.method, &params, raw).await;
        if let Some(legacy) = legacy {
            protect_response(&mut response, legacy.authority(self.mcp.sessions.clone()));
        }
        response
    }

    async fn dispatch(&self, id: Value, method: &str, params: &Value, raw: &str) -> Response {
        let sse = accepts_only_sse(self.headers);
        let mut output = ToolOutput::default();
        let result = match method {
            "ping" => Ok(json!({})),
            "tools/list" => self.list_tools(&id, params, &mut output).await,
            "tools/call" => self.invoke_tool(&id, params, raw, sse, &mut output).await,
            "resources/list" => self.list_resources().await,
            "resources/read" => self.read_resource(&id, params).await,
            _ => Err(self.rpc_error(Some(id.clone()), -32601, "Method not found", StatusCode::OK)),
        };
        let format = if method == "tools/call" {
            self.format
        } else {
            McpResultFormat::LegacyDual
        };
        match result {
            Ok(result) => self
                .mcp
                .render_result(self.ext, &id, (sse, format), result, output),
            Err(response) => response,
        }
    }

    /// List the tools as the cached serialized catalog in `output.raw`.
    async fn list_tools(
        &self,
        id: &Value,
        params: &Value,
        output: &mut ToolOutput,
    ) -> Result<Value, Response> {
        if params.get("cursor").is_some() {
            return Err(self.bad_params(Some(id.clone()), "Invalid cursor"));
        }
        let catalog = self.mcp.catalog(self.access).await;
        output.raw = Some(catalog.map_err(|error| self.mcp.core.reject(self.ext, error))?);
        Ok(Value::Null)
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
        // Empty data accounts for nested MCP envelopes and the quoted text copy.
        let inbox_budget = if name == "session_inbox" {
            let bytes = mcp_inbox_budget(BOUNDED_RAW_BYTES, id, only_sse);
            InboxBudget {
                bytes,
                include_text_copy: true,
            }
        } else {
            InboxBudget::default()
        };
        let call = ToolCall {
            access: self.access,
            name,
            params,
            raw,
            inbox_budget,
            ext: self.ext,
            transport: self.ext.get(),
            result_format: self.format,
        };
        let identity = &self.mcp.core.config().identity;
        let result = self.mcp.call_tool(call, output).await;
        // CL-410 refreshes structured replies on replay. Raw handlers pass null here.
        let wait = name != "service_info";
        Ok(identity
            .with_pending_notes(self.access, &params["arguments"], result, wait)
            .await)
    }

    async fn list_resources(&self) -> Result<Value, Response> {
        let identity = &self.mcp.core.config().identity;
        let tools = identity
            .agent_has_action(self.access, worker_read("project_list"))
            .await;
        let mut resources = vec![resource(STATUS_URI, "Checklist connection status")];
        match tools {
            Ok(true) => resources.push(resource(PROJECTS_URI, "Checklist projects")),
            Ok(false) => (),
            Err(error) => return Err(self.mcp.core.reject(self.ext, error)),
        }
        Ok(json!({"resources":resources}))
    }

    async fn read_resource(&self, id: &Value, params: &Value) -> Result<Value, Response> {
        let data = match params["uri"].as_str() {
            Some(STATUS_URI) => self.mcp.core.service_info(Some(self.access), None).await,
            Some(PROJECTS_URI) => {
                self.mcp
                    .dispatch
                    .read_named(self.access, "project_list", &json!({}))
                    .await
            }
            _ => return Err(self.bad_params(Some(id.clone()), "Unknown resource URI")),
        };
        match data {
            Ok(data) => Ok(
                json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":data.to_string()}]}),
            ),
            Err(error) => Err(self.mcp.core.refused_read(self.ext, error)),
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
    let fixture = include_str!("../../checklist-api-base/tests/fixtures/json-numbers.json");
    let cases: Vec<NumberCase<'_>> = serde_json::from_str(fixture).unwrap();
    for (token, finite, _, integer_id, _) in cases {
        let input = format!(r#"{{"jsonrpc":"2.0","id":{token},"method":"ping"}}"#);
        let frame = read_mcp_body(Body::from(input), ORDINARY_FRAME_BYTES)
            .await
            .unwrap();
        let parsed = parse_mcp_rpc(&frame);
        assert_eq!(parsed.is_ok(), finite, "{token}");
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(McpInputError::InvalidJson) => continue,
            Err(McpInputError::TooLarge) => panic!("unexpected size refusal for {token}"),
        };
        let id = parsed.as_ref().and_then(|(rpc, _)| rpc.id.as_ref());
        assert_eq!(parsed.is_some() && valid_rpc_id(id), integer_id, "{token}");
        assert!(token != "-0" || id.and_then(Value::as_i64) == Some(0));
    }
}

#[cfg(test)]
#[tokio::test]
async fn single_pass_mcp_parse_preserves_strict_errors() {
    for (raw, expected) in [
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{"a":1,"a":2}}"#,
            Err(McpInputError::InvalidJson),
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"ping"}"#,
            Err(McpInputError::InvalidJson),
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","extra":true}"#,
            Ok(false),
        ),
        (r#"{"jsonrpc":"2.0","id":1,"method":"foo{bar"}"#, Ok(true)),
    ] {
        let frame = read_mcp_body(Body::from(raw), ORDINARY_FRAME_BYTES)
            .await
            .unwrap();
        assert_eq!(
            parse_mcp_rpc(&frame).map(|opt| opt.is_some()),
            expected,
            "{raw}"
        );
    }
}
