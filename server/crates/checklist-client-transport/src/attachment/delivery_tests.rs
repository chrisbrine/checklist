use super::*;
use checklist_domain::identity::Digest;
use uuid::Uuid;

struct StubCleanup;
impl HoldRelease for StubCleanup {
    async fn release(&self, _: Value) -> std::result::Result<Value, Error> {
        Ok(json!({}))
    }
}

struct StubBroker {
    client: Client,
    reacquire: std::result::Result<Value, Error>,
}

impl Broker for StubBroker {
    type Cleanup = StubCleanup;
    fn cleanup(&self) -> Self::Cleanup { StubCleanup }
    fn object_client(&self) -> &Client { &self.client }
    fn permits_fixture_url(&self, _: &Url) -> bool { true }
    async fn verify(&mut self) -> std::result::Result<(), Error> { Ok(()) }
    async fn command(&mut self, _: &'static str, args: Value) -> std::result::Result<Value, Error> {
        Ok(json!({"command_outcome": "succeeded", "data": {"read_hold_id": args["read_hold_id"]}}))
    }
    async fn admit(&mut self) -> std::result::Result<Admission, Error> {
        Ok(serde_json::from_value(json!({"command_id": Uuid::new_v4(), "command_admission": "proof"})).unwrap())
    }
    async fn admitted_command(&mut self, _: &'static str, _: &Value, _: &Admission) -> std::result::Result<Value, Error> {
        self.reacquire.clone()
    }
    fn file(&self, _: u64, _: Instant) -> io::Result<(LocalStream, String)> {
        Err(io::Error::other("unused"))
    }
    fn verify_workspace(&self) -> io::Result<()> { Ok(()) }
}

fn test_client() -> Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::new()
}

fn download() -> Download {
    Download {
        project: "proj-1".into(), attachment: "att-1".into(),
        representation: "original".into(), version: Some(2), whole: false,
    }
}

fn lease_reply(size: u64, bytes: &[u8], unavailable: Option<Value>) -> Value {
    let mut data = json!({
        "id": "att-1", "project_id": "proj-1", "representation": "original",
        "object_id": Uuid::new_v4(), "object_version": 2,
        "size": size, "offset": 0, "length": size,
        "sha256": Digest::hash(bytes), "read_hold_id": Uuid::new_v4()
    });
    if let Some(reason) = unavailable {
        data["transfer_unavailable"] = reason;
    }
    json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": false, "structuredContent": {
        "command_id": Uuid::new_v4(), "command_outcome": "succeeded", "data": data
    }}})
}

#[tokio::test]
async fn zero_byte_transfer_unavailable_is_refused_with_selector_and_next_step() {
    let mut broker = StubBroker { client: test_client(), reacquire: Err(Error::Network) };
    let deadline = Instant::now() + Duration::from_secs(30);
    let reply = lease_reply(0, b"", Some(json!({"reason": "object_removing"})));
    let out = download().deliver(&mut broker, reply, deadline).await;
    assert_eq!(out["result"]["isError"], true);
    let err = &out["result"]["structuredContent"]["error"];
    assert_eq!(err["code"], "ATTACHMENT_LEASE_MISMATCH");
    assert_eq!(err["details"]["reason"], "object_removing");
    assert_eq!(err["details"]["affected_selector"]["attachment_id"], "att-1");
    assert_eq!(err["details"]["affected_selector"]["object_version"], 2);
    assert_eq!(err["details"]["next_step"]["tool"], "attachment_read");
    assert_eq!(err["details"]["next_step"]["arguments"]["representation"], "metadata");
}

async fn assert_stale_lease_refusal(
    code: &str, details: Value, expected_tool: &str, expected_rep: Option<&str>, deadline: Instant,
) {
    let mut broker = StubBroker {
        client: test_client(),
        reacquire: Ok(json!({"command_id": Uuid::new_v4(), "command_outcome": "rejected", "error": {"code": code, "details": details}})),
    };
    let reply = lease_reply(5, b"hello", Some(json!({"reason": "read_hold_closed"})));
    let out = download().deliver(&mut broker, reply, deadline).await;
    let err = &out["result"]["structuredContent"]["error"];
    assert_eq!(err["code"], "ATTACHMENT_LEASE_REFUSED", "{code}");
    assert_eq!(err["details"]["server_error"], code);
    assert_eq!(err["details"]["server_details"], details);
    assert_eq!(err["details"]["affected_selector"]["attachment_id"], "att-1");
    assert_eq!(err["details"]["next_step"]["tool"], expected_tool);
    if let Some(rep) = expected_rep {
        assert_eq!(err["details"]["next_step"]["arguments"]["representation"], rep);
    }
}

#[tokio::test]
async fn stale_lease_reacquire_refusals_preserve_selector_details_and_next_step() {
    let deadline = Instant::now() + Duration::from_secs(30);
    assert_stale_lease_refusal("ORIGINAL_CLEANED", json!({"availability": "cleaned"}), "attachment_read", Some("metadata"), deadline).await;
    assert_stale_lease_refusal("REVISION_CONFLICT", json!({"current_revision": 7}), "attachment_read", Some("metadata"), deadline).await;
    assert_stale_lease_refusal("FORBIDDEN", json!({}), "project_list", None, deadline).await;
}

#[tokio::test]
async fn stale_lease_returning_object_changed_refuses_without_preview_fallback() {
    let deadline = Instant::now() + Duration::from_secs(30);
    let obj = Uuid::new_v4();
    let initial = json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": false, "structuredContent": {
        "command_id": Uuid::new_v4(), "command_outcome": "succeeded", "data": {
            "id": "att-1", "project_id": "proj-1", "representation": "original",
            "object_id": obj, "object_version": 2, "size": 5, "offset": 0, "length": 5,
            "sha256": Digest::hash(b"hello"), "read_hold_id": Uuid::new_v4(),
            "transfer_unavailable": {"reason": "read_hold_closed"}
        }
    }}});
    let mut broker = StubBroker {
        client: test_client(),
        reacquire: Ok(json!({"command_id": Uuid::new_v4(), "command_outcome": "succeeded", "data": {
            "id": "att-1", "project_id": "proj-1", "representation": "original",
            "object_id": obj, "object_version": 2, "size": 5, "offset": 0, "length": 5,
            "sha256": Digest::hash(b"hello"), "read_hold_id": Uuid::new_v4(),
            "transfer_unavailable": {"reason": "object_changed"}
        }})),
    };
    let out = download().deliver(&mut broker, initial, deadline).await;
    let err = &out["result"]["structuredContent"]["error"];
    assert_eq!(err["code"], "ATTACHMENT_LEASE_MISMATCH");
    assert_eq!(err["details"]["reason"], "object_changed");
    assert_eq!(err["details"]["affected_selector"]["object_version"], 2);
    assert_eq!(err["details"]["next_step"]["arguments"]["representation"], "metadata");
}
