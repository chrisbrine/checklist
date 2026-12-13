//! MCP request helpers shared by the assembled registry cases.

use super::*;

impl Fixture {
    pub(super) async fn call(
        &self,
        token: &str,
        method: &str,
        args: Value,
        transport: &str,
        refusal: &str,
    ) -> Value {
        self.rpc(
            token,
            "tools/call",
            Some(method),
            args,
            (transport, refusal),
        )
        .await["result"]["structuredContent"]
            .clone()
    }

    /// `tools/call` with a minted command admission, as the broker sends a new
    /// write. Returns the structured result and the admitted command ID.
    pub(super) async fn admitted_call(
        &self,
        token: &str,
        name: &str,
        mut args: Value,
        projection: (&str, &str),
    ) -> (Value, String) {
        let admission = self.service.mint(token, Audience::Agent).await.unwrap();
        let command = admission.command_id.to_string();
        args["command_id"] = json!(command);
        let meta = json!({"checklist/command-admission":admission.proof()});
        let call = ("tools/call", Some(name));
        let reply = self.rpc_with(token, call, args, projection, meta).await;
        (reply["result"]["structuredContent"].clone(), command)
    }

    pub(super) async fn rpc(
        &self,
        token: &str,
        method: &str,
        name: Option<&str>,
        args: Value,
        projection: (&str, &str),
    ) -> Value {
        self.rpc_with(token, (method, name), args, projection, json!({}))
            .await
    }

    async fn rpc_with(
        &self,
        token: &str,
        (method, name): (&str, Option<&str>),
        args: Value,
        projection: (&str, &str),
        meta: Value,
    ) -> Value {
        let (transport, refusal) = projection;
        let mut request = format!(
            "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: {transport}\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: {method}\r\nX-Core-Test-Budget: {refusal}"
        );
        let mut params = json!({"_meta":meta});
        params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2026-07-28");
        if let Some(name) = name {
            request.push_str(&format!("\r\nMcp-Name: {name}"));
            params["name"] = json!(name);
            params["arguments"] = args;
        }
        let body = json!({"jsonrpc":"2.0","id":41,"method":method,"params":params}).to_string();
        let (status, wire) = self.request(&request, &body).await;
        assert_eq!(status, 200);
        let data = if transport == "text/event-stream" {
            wire.strip_prefix("event: message\ndata: ")
                .unwrap()
                .trim_end()
        } else {
            &wire
        };
        let data: Value = serde_json::from_str(data).unwrap();
        assert_eq!(data["id"], 41);
        data
    }
}
