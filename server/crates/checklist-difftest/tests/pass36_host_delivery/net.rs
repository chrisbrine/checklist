//! Real loopback routes: MCP, `GET /v1/host/deliveries/hints` and the host receipt route.

use crate::suite_pass36_host_delivery::fixtures::Fixture;
use crate::suite_pass36_host_delivery::loopback::{mcp_rpc, read_json};
use checklist_client_transport::sse::Sse;
use checklist_domain::identity::Audience;
use checklist_store_activity_service::activity::CursorKey;
use checklist_store_admission::Admission;
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::IdentityService;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinHandle, time::timeout};

/// Tools that the native broker admits as commands before the MCP call.
const COMMANDS: &[&str] = &[
    "work_claim",
    "work_handoff_offer",
    "work_handoff_accept",
    "triage_orchestrate",
    "group_membership",
    "message_send",
    "message_mentions_prepare",
    "message_ack",
    "session_attach_task",
];

pub(crate) struct Net {
    client: Client,
    base: String,
    server: JoinHandle<()>,
    wake: watch::Sender<()>,
    service: Arc<IdentityService>,
}

impl Drop for Net {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// One container host's open hint stream, read the way the relay reads it.
pub(crate) struct Hints(Sse);

impl Hints {
    /// The next delivery hint. A hint never arrives without a matching committed queue event.
    pub(crate) async fn next(&mut self) -> Value {
        let frame = timeout(Duration::from_secs(10), self.0.next())
            .await
            .expect("hint frame within 10 seconds")
            .unwrap()
            .expect("open hint stream");
        assert_eq!(frame.event, "delivery", "{}", frame.data);
        assert_eq!(frame.id.map(|id| id.len()), Some(59), "sealed checkpoint");
        serde_json::from_str(&frame.data).unwrap()
    }

    /// Require no frame within a bounded window after the committed-change signal.
    pub(crate) async fn assert_silent(&mut self) {
        if let Ok(frame) = timeout(Duration::from_millis(750), self.0.next()).await {
            let frame = frame.unwrap().map(|frame| frame.data);
            panic!("unexpected hint frame: {frame:?}");
        }
    }
}

impl Net {
    pub(crate) async fn start(fixture: &Fixture) -> Self {
        let (wake, changes) = watch::channel(());
        let hints = checklist_server::base::hint_router_for_fixture(
            fixture.service.clone(),
            changes,
            None,
            CursorKey::new(1, [36; 32]),
        );
        let (base, server) = fixture.serve_registry(Some(hints)).await;
        let client = Client::builder().no_proxy().build().unwrap();
        let service = fixture.service.clone();
        Self {
            client,
            base,
            server,
            wake,
            service,
        }
    }

    /// Mint one command admission the way the native broker does for each write.
    pub(crate) async fn admit(&self, who: &Credentials) -> Admission {
        self.service
            .mint(&who.access_token, Audience::Agent)
            .await
            .unwrap()
    }

    /// The committed-change signal the server raises after each write.
    pub(crate) fn commit(&self) {
        self.wake.send(()).unwrap();
    }

    pub(crate) async fn tool(&self, who: &Credentials, tool: &str, args: Value) -> Value {
        if !COMMANDS.contains(&tool) {
            return self.call(who, tool, args, json!({})).await;
        }
        self.admitted(who, tool, args, &self.admit(who).await).await
    }

    /// Call a command with an explicit admission; replaying it reuses the same admission.
    pub(crate) async fn admitted(
        &self,
        who: &Credentials,
        tool: &str,
        mut args: Value,
        admission: &Admission,
    ) -> Value {
        args["command_id"] = json!(admission.command_id.to_string());
        let meta = json!({"checklist/command-admission":admission.proof()});
        self.call(who, tool, args, meta).await
    }

    async fn call(&self, who: &Credentials, tool: &str, args: Value, meta: Value) -> Value {
        let params = json!({"name":tool,"arguments":args,"_meta":meta});
        let (client, base) = (&self.client, &self.base);
        let reply = mcp_rpc(
            client,
            base,
            &who.access_token,
            "tools/call",
            Some(tool),
            params,
        );
        reply.await["result"].to_owned()
    }

    pub(crate) async fn ok(&self, who: &Credentials, tool: &str, args: Value) -> Value {
        let result = self.tool(who, tool, args.clone()).await;
        let error = &result["structuredContent"]["error"];
        assert_ne!(
            result["isError"], true,
            "{tool} as {} with {args}: {error}",
            who.issuer_id
        );
        result["structuredContent"].to_owned()
    }

    pub(crate) async fn err(&self, who: &Credentials, tool: &str, args: Value) -> Value {
        let result = self.tool(who, tool, args).await;
        assert_eq!(result["isError"], true, "{tool} must refuse: {result}");
        result["structuredContent"].to_owned()
    }

    /// Open the machine's hint stream with or without the wake-context opt-in header.
    pub(crate) async fn hints(&self, machine: &Credentials, wake_context: bool) -> Hints {
        let url = format!(
            "{}{}",
            self.base,
            checklist_api_identity::desktop_observations::HINTS_PATH
        );
        let request = self.client.get(url).bearer_auth(&machine.access_token);
        let mut sse = Sse::open_delivery_hints(request, None, wake_context)
            .await
            .unwrap();
        let ready = sse.next().await.unwrap().unwrap();
        assert_eq!((ready.event.as_str(), ready.data.as_str()), ("ready", "{}"));
        Hints(sse)
    }

    /// Post one container relay receipt for `delivery` as `machine`.
    pub(crate) async fn receipt(
        &self,
        machine: &Credentials,
        delivery: &str,
        recipient: (&str, i64),
        result: Value,
    ) -> (StatusCode, Value) {
        let url = format!("{}/v1/host/deliveries/{delivery}/result", self.base);
        let body = json!({"recipient_session_id":recipient.0,"recipient_generation":recipient.1,
            "container_result":result});
        let request = self.client.post(url).bearer_auth(&machine.access_token);
        let request = request.header("content-type", "application/json");
        read_json(request.body(body.to_string()).send().await.unwrap()).await
    }
}
