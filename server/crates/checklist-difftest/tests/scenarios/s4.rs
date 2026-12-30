use crate::{
    assembly::{Assembly, binding, json_response},
    desktop_broker::{Broker, Connection, Frames, registration},
    identity_fixture::{Key, PROJECT},
    linked_round::owner,
    steps::{approve_binding, project_query, query, rows, run, text},
    tickets::{queued_ticket, seed_project},
    work_support::{claim_args, status},
};
use checklist_api_identity::desktop_observations::{DesktopProvider, Target};
use checklist_domain::identity::{BrokerBinding, Digest};
use checklist_store_identity::Credentials;
use reqwest::{Method, StatusCode};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::{
    os::{
        fd::AsRawFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::Path,
};
use uuid::Uuid;

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: assembled HTTPS, PostgreSQL and Garage"
)]
async fn s4_relay_and_handoff() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "W2 desktop relay").await;
    let host = Host::new(&server).await;
    let note = owner(
        &server,
        "message_send",
        json!({
            "task_id":ticket, "body":"W2 note for the idle desktop", "expects_reply":true,
            "recipient":{"kind":"session","session_id":host.agent.issuer_id},
            "expected_recipient_generation":"1",
        }),
    )
    .await;
    assert_eq!(status(&server, &ticket).await, "queued");
    assert_eq!(
        note["deliveries"][0]["recipient_session_id"],
        host.agent.issuer_id
    );
    assert_eq!(note["deliveries"][0]["state"], "queued");
    let socket = server.directory.join("w2-claude.sock");
    let mut broker = host.start_fixture(&server, &socket).await;
    host.replay_host_observations(&server, &mut broker, &socket, &note)
        .await;
    let claim = run(&server, &host.agent, "work_claim", claim_args(&ticket, 1)).await;
    assert_eq!(status(&server, &ticket).await, "active");
    host.check_closure(&server, &mut broker, &ticket, &claim)
        .await;
    broker.finish().await;
    assert_fallback(&server, &ticket).await;
}

struct Host {
    machine: Credentials,
    agent: Credentials,
    target: Target,
    binding: BrokerBinding,
    pkcs8: Vec<u8>,
}

impl Host {
    async fn new(server: &Assembly) -> Self {
        let conversation = Uuid::new_v4().to_string();
        let mut binding = binding(
            "worker",
            &conversation,
            &["session_inbox", "message_send", "work_claim"],
        );
        binding.provider = "claude".into();
        binding.binding_scope = "claude_desktop".into();
        binding.workspace_id = "w2-mac-relay-root".into();
        binding.native_installation = "fixture-w2-mac-host".into();
        let random = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random)
            .unwrap()
            .as_ref()
            .to_vec();
        let key = Key::from_pkcs8(&pkcs8);
        let machine = approve_binding(server, &key, "w2-mac-relay", &binding).await;
        let agent = server.enroll(&machine, &key, &binding).await;
        let target = Target {
            project_id: PROJECT.into(),
            session_id: agent.issuer_id.clone(),
            recipient_generation: 1,
            installation: binding.native_installation.clone(),
            conversation: conversation.parse().unwrap(),
            provider: DesktopProvider::Claude,
        };
        Self {
            machine,
            agent,
            target,
            binding,
            pkcs8,
        }
    }

    async fn start_fixture(&self, server: &Assembly, socket: &Path) -> Broker {
        let listener = UnixListener::bind(socket).unwrap();
        let fd = listener.as_raw_fd();
        let action = registration(
            &self.target,
            &self.binding,
            json!({"provider":"fixture_claude", "listener_fd":fd}),
        );
        let connection = Connection {
            origin: &server.origin,
            ca: std::str::from_utf8(server.ca_pem()).unwrap(),
            identity: server.db.store.identity(),
        };
        let mut broker = Broker::spawn(connection, &self.machine, &self.pkcs8, action, &[fd]).await;
        assert_eq!(broker.control.receive().await["ready"], true);
        broker
    }

    async fn post(&self, server: &Assembly, route: &str, body: Value) -> Value {
        let mut body = body;
        body["target"] = json!(self.target);
        let (_, reply) = json_response(
            server
                .request(Method::POST, &format!("/v1/host/{route}"))
                .bearer_auth(&self.machine.access_token)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string()),
            StatusCode::OK,
        )
        .await;
        reply["data"].clone()
    }

    async fn replay_host_observations(
        &self,
        server: &Assembly,
        broker: &mut Broker,
        socket: &Path,
        note: &Value,
    ) {
        let dispatch = broker.control(json!({"kind":"dispatch"})).await;
        assert_eq!(dispatch["dispatch"], "transport_written");
        let mut callback = Frames::new(UnixStream::connect(socket).unwrap());
        callback
            .send(&json!({"type":"control","action":"peer_message_status",
            "orig_msg_id":note["id"],"status":"held"}))
            .await;
        callback.expect_eof().await;
        let held = self.received(server, note).await;
        assert_eq!(held["receipt"]["state"], "held");
        assert_eq!(held["received"], false);

        let delivery = text(&note["deliveries"][0], "id");
        self.record_uncertainty(server, delivery).await;
        let received = self.received(server, note).await;
        assert_eq!(received["receipt"]["state"], "delivery_uncertain");
        assert_eq!(received["receipt"]["transport_outcome"], "delivered");
        assert_eq!(received["received"], false);
        let inbox = query(
            server,
            &self.agent,
            &format!("/v1/projects/{PROJECT}/inbox"),
            &[],
        )
        .await;
        assert!(
            rows(&inbox, "deliveries")
                .iter()
                .any(|row| row["id"] == delivery)
        );
    }

    async fn record_uncertainty(&self, server: &Assembly, delivery: &str) {
        let (lease, intent): (Uuid, Uuid) = sqlx::query_as(
            "SELECT j.lease_owner,a.intent_id FROM checklist.delivery_effect_attempts a
             JOIN checklist.worker_jobs j ON j.id=a.job_id AND j.lease_epoch=a.lease_epoch
             WHERE a.project_id=$1 AND a.delivery_id=$2",
        )
        .bind(PROJECT)
        .bind(delivery)
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        // Replay the 6C failure receipt on the real broker's admitted effect.
        let uncertain = self.post(server, &format!("deliveries/{delivery}/result"),
            json!({"effect":{"lease":lease,"intent":intent,"result":{"kind":"uncertain","receipt":{
                "stage":"native_reply_record_failed","failed_write":"native_reply_record",
                "attempts":3,"route_generation":"1",
            }}}})).await;
        assert_eq!(uncertain["recorded"], true);
    }

    async fn received(&self, server: &Assembly, note: &Value) -> Value {
        let path = format!("/v1/agents/{}/received", self.agent.issuer_id);
        let page = project_query(server, &server.db.owner, &path, &[]).await;
        rows(&page, "items")
            .iter()
            .find(|row| row["message_id"] == note["id"])
            .expect("owner can see the exact desktop delivery")
            .clone()
    }

    async fn check_closure(
        &self,
        server: &Assembly,
        broker: &mut Broker,
        ticket: &str,
        claim: &Value,
    ) {
        let process = json!({"state":"gone","digest":Digest::hash(b"W2 recorded process witness")});
        let registry =
            json!({"state":"absent","digest":Digest::hash(b"W2 recorded registry witness")});
        let missing = json!({"state":"unavailable"});
        let report = |process: &Value, registry: &Value| {
            json!({"observation":{
                "kind":"closure","process":process,"registry":registry,
            }})
        };
        for (p, r) in [(&process, &missing), (&missing, &registry)] {
            let reply = self.post(server, "observations", report(p, r)).await;
            assert_eq!(reply["state"], "unknown");
            assert_eq!(status(server, ticket).await, "active");
        }
        let closed = broker.control(json!({"kind":"lifecycle"})).await;
        assert_eq!(closed["state"], "ended");
        assert_eq!(closed["released_attempt_ids"], json!([claim["id"]]));
        assert_eq!(status(server, ticket).await, "queued");
    }
}

async fn assert_fallback(server: &Assembly, ticket: &str) {
    let conversation = Uuid::new_v4().to_string();
    let mut binding = binding(
        "worker",
        &conversation,
        &["codex_thread_start", "session_attach_task", "task_get"],
    );
    binding.binding_scope = "codex_desktop".into();
    // Workspace grant IDs are global, including across these two machines.
    binding.workspace_id = "w2-codex-without-reporter-root".into();
    let key = Key::new();
    let machine = approve_binding(server, &key, "w2-codex-without-reporter", &binding).await;
    let caller = server.enroll(&machine, &key, &binding).await;
    let fallback = run(
        server,
        &caller,
        "codex_thread_start",
        json!({"task_id":ticket}),
    )
    .await;
    assert_eq!(fallback["state"], "unavailable");
    assert_eq!(fallback["fallback"]["owner_send_required"], true);
    assert_eq!(fallback["fallback"]["kind"], "composer_owner_send");
    assert!(fallback.get("host_request").is_none());
    assert!(fallback.get("thread_id").is_none());
    assert_eq!(status(server, ticket).await, "queued");
}
