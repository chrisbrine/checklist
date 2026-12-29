//! CL-701 and CL-710 end-to-end `serve_io` tests on the container host channel path.

use super::*;

type StallGate = Arc<(
    std::sync::atomic::AtomicBool,
    std::sync::atomic::AtomicBool,
    std::sync::Mutex<bool>,
    std::sync::Condvar,
)>;

struct RelayShimHost {
    tools: Vec<Value>,
    declared: checklist_cli_container_relay::DeclaredCatalogs,
    key: String,
    reconnected: bool,
    supervisor: Supervisor,
}

impl Host for RelayShimHost {
    type Session = Uuid;
    fn conversation(&self, _: &Value) -> Result<ConversationTarget, Refusal> {
        Ok(ConversationTarget::root(Uuid::from_u128(701)))
    }
    async fn recheck(&self) -> Result<(), Refusal> {
        self.supervisor.check().await
    }
    fn close(&self) {
        self.supervisor.close();
    }
    fn stored_catalog(&self) -> Tools {
        Tools {
            shared: Arc::from(self.tools.as_slice()),
            ..Tools::default()
        }
    }
    fn git_capture_available(&self) -> bool {
        false
    }
    fn held_conversations(&self, _: Instant) -> Option<BTreeSet<Uuid>> {
        None
    }
    fn can_release_checkout(&self, _: &mut Uuid) -> bool {
        true
    }
    fn declared_catalog(&self) -> (DeclaredSnapshot, bool) {
        (self.declared.get(&self.key), self.reconnected)
    }
    fn remember_declared(&self, s: DeclaredSnapshot) {
        self.declared.remember(&self.key, s);
    }
    async fn enroll(
        &mut self,
        t: &ConversationTarget,
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _: (&Value, Instant),
    ) -> io::Result<Enrollment<Uuid>> {
        Ok(BeforeDispatch::Finished(Ok((
            t.conversation,
            self.stored_catalog(),
        ))))
    }
    async fn exchange(
        &mut self,
        _: &mut Uuid,
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        req: Value,
        _: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let content = json!([{"type":"text","text":"{\"connected\":true}"}]);
        let reply = json!({"jsonrpc":"2.0","id":req["id"],"result":{"isError":false,"content":content,"structuredContent":{"connected":true}}});
        Ok(Some((
            reply,
            checklist_client::commands::mcp::channel::Disposition::Continue,
        )))
    }
}

async fn exchange_all(host: &mut impl Host, requests: &[Value]) -> Vec<Value> {
    let ((mut client, input), (output, replies)) = (duplex(64 * 1024), duplex(64 * 1024));
    let provider = async move {
        for req in requests {
            client
                .write_all(format!("{req}\n").as_bytes())
                .await
                .unwrap();
        }
        drop(client);
        let mut lines = BufReader::new(replies).lines();
        let mut seen = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            seen.push(serde_json::from_str(&line).unwrap());
        }
        seen
    };
    let (seen, served) = tokio::join!(provider, serve_io(host, (ORIGIN, false), input, output));
    served.unwrap();
    seen
}

/// CL-701 end-to-end through `serve_io` (`shim::container::run_on` + `broker::serve`).
#[tokio::test]
async fn serve_io_restart_guides_drifted_catalog_and_stays_silent_when_current() {
    let fixture = Fixture::new();
    let state = fixture.dir.join("state");
    let uid = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&state).unwrap());
    let key = checklist_cli_container_relay::channel_key("c1", (41, 41), (40, 40));
    let v1 = vec![
        json!({"name":"work_submit","inputSchema":{"type":"object","properties":{"capture_id":{"type":"string"}}}}),
    ];
    let v2 = vec![
        json!({"name":"work_submit","inputSchema":{"type":"object","properties":{"capture_id":{"type":"string"},"sha256":{"type":"string"}}}}),
    ];
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}});
    let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}});
    let call = |id| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"service_info","arguments":{}}});
    let make = |tools, reconnected| RelayShimHost {
        tools,
        declared: checklist_cli_container_relay::DeclaredCatalogs::open(&state, uid),
        key: key.clone(),
        reconnected,
        supervisor: Supervisor::new(|| Ok(()), RECHECK_BOUND, true),
    };
    let _ = exchange_all(&mut make(v1.clone(), false), &[init, list]).await;
    let same = exchange_all(&mut make(v1, true), &[call(3)]).await;
    assert!(
        same[0]["result"]["structuredContent"]
            .get("tool_catalog")
            .is_none()
    );
    let drifted = exchange_all(&mut make(v2, true), &[call(4)]).await;
    let info = &drifted[0]["result"]["structuredContent"]["tool_catalog"];
    assert_eq!(info["current"], false);
    assert_eq!(info["changed_tools"], json!(["work_submit"]));
    assert_eq!(
        info["next_step"],
        checklist_client::commands::mcp::listing::STALE_GUIDANCE
    );
    assert!(
        drifted
            .iter()
            .any(|m| m["method"] == "notifications/tools/list_changed")
    );
}

/// CL-710 end-to-end through `serve_io` on a single-thread runtime with a > 3 s recheck stall.
#[tokio::test(flavor = "current_thread")]
async fn serve_io_completes_mcp_call_without_waiting_for_three_second_recheck_stall() {
    use std::sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    let fixture = Fixture::new();
    let state = fixture.dir.join("state");
    let uid = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&state).unwrap());
    let gate: StallGate = Arc::new((
        AtomicBool::new(false),
        AtomicBool::new(false),
        Mutex::new(false),
        Condvar::new(),
    ));
    let probe = Arc::clone(&gate);
    let mut host = RelayShimHost {
        tools: Vec::new(),
        declared: checklist_cli_container_relay::DeclaredCatalogs::open(&state, uid),
        key: "k".into(),
        reconnected: false,
        supervisor: Supervisor::new(
            move || {
                probe.0.store(true, Ordering::SeqCst);
                let _ = probe.3.wait_timeout_while(
                    probe.2.lock().unwrap(),
                    Duration::from_millis(3100),
                    |r| !*r,
                );
                probe.1.store(true, Ordering::SeqCst);
                Ok(())
            },
            RECHECK_BOUND,
            true,
        ),
    };
    let ((client, input), (output, replies)) = (duplex(64 * 1024), duplex(64 * 1024));
    let ((), served) = tokio::join!(
        drive_stalled_recheck_client(client, replies, gate),
        serve_io(&mut host, (ORIGIN, false), input, output)
    );
    served.unwrap();
}

async fn drive_stalled_recheck_client(
    mut client: tokio::io::DuplexStream,
    replies: tokio::io::DuplexStream,
    gate: StallGate,
) {
    use std::sync::atomic::Ordering;
    let call = |id| {
        format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"service_info","arguments":{}}})
        )
    };
    let mut lines = BufReader::new(replies).lines();
    client.write_all(call(1).as_bytes()).await.unwrap();
    let _ = lines.next_line().await.unwrap().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !gate.0.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let start = std::time::Instant::now();
    client.write_all(call(2).as_bytes()).await.unwrap();
    let mut got = Value::Null;
    while got["id"] != 2 {
        got = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    }
    assert!(start.elapsed() < Duration::from_secs(1) && !gate.1.load(Ordering::SeqCst));
    drop(client);
    while lines.next_line().await.unwrap().is_some() {}
    *gate.2.lock().unwrap() = true;
    gate.3.notify_all();
}
