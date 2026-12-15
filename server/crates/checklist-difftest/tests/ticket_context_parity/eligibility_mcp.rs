use super::eligibility_harness::EligibilityHarness;
use super::*;
use checklist_store_identity::Credentials;

impl EligibilityHarness {
    pub(super) async fn mcp(
        &self,
        caller: &Credentials,
        tool: &str,
        args: &Value,
        admission: Option<&Value>,
    ) -> Value {
        let proto = "2026-07-28";
        let mut meta = json!({
            "io.modelcontextprotocol/protocolVersion": proto,
            "io.modelcontextprotocol/clientInfo": {"name": "cl632-test", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        if let Some(proof) = admission {
            meta["checklist/command-admission"] = proof.clone();
        }
        let body = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": args, "_meta": meta},
        });
        let resp = self
            .client
            .post(self.url.join("mcp").unwrap())
            .bearer_auth(&caller.access_token)
            .header("Mcp-Protocol-Version", proto)
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", tool)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let (status, text) = (resp.status(), resp.text().await.unwrap());
        assert_eq!(status, StatusCode::OK, "mcp {tool}: {text}");
        serde_json::from_str::<Value>(&text).unwrap()["result"].take()
    }
}
