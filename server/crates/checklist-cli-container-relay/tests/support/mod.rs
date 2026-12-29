//! A host and the front end of a broker channel for tests of the public `broker::serve`.

use checklist_cli_container_relay::{
    ConversationTarget, EnrollRefusal, Refusal, Tools,
    broker::{self, Enrollment, Host},
};
use checklist_client::commands::mcp::{
    channel::{
        BeforeDispatch, BrokerIo, BrokerReply, Disposition, decode_frame, read_frame_into,
        write_frame,
    },
    tool_error_details,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader, duplex},
    time::Instant,
};
use uuid::Uuid;

const ORIGIN: &str = "https://checklist.example.test";

/// A host whose conversations enroll with `catalog`, or fail with `refusal`.
pub struct TestHost {
    pub read_only: bool,
    pub discovery_current: bool,
    pub catalog: Tools,
    pub refusal: Option<fn() -> EnrollRefusal>,
    /// Answer each call as the server refuses a hand-in without a capture.
    pub refuse_calls: bool,
}

impl Default for TestHost {
    fn default() -> Self {
        Self {
            read_only: false,
            discovery_current: true,
            catalog: Tools::default(),
            refusal: None,
            refuse_calls: false,
        }
    }
}

impl Host for TestHost {
    type Session = ();

    async fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        let id = request["params"]["_meta"]["conversation"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(Refusal::NoSessionId)?;
        Ok(ConversationTarget::root(id))
    }

    async fn recheck(&self) -> Result<(), Refusal> {
        Ok(())
    }

    fn close(&self) {}

    fn discovery_current(&self) -> bool {
        self.discovery_current
    }

    fn stored_catalog(&self) -> Tools {
        self.catalog.clone()
    }

    fn git_capture_available(&self) -> bool {
        false
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn held_conversations(&self, _: Instant) -> Option<BTreeSet<Uuid>> {
        None
    }

    fn can_release_checkout(&self, _: &mut ()) -> bool {
        true
    }

    async fn enroll(
        &mut self,
        _: &ConversationTarget,
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _: (&Value, Instant),
    ) -> io::Result<Enrollment<()>> {
        let refused = self.refusal.map(|refusal| refusal());
        Ok(BeforeDispatch::Finished(
            refused.map_or_else(|| Ok(((), self.catalog.clone())), Err),
        ))
    }

    async fn exchange(
        &mut self,
        _: &mut (),
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        _: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let id = request["id"].clone();
        let reply = if self.refuse_calls {
            let field = json!({"field":"evidence_manifest.source_capture.capture_id"});
            let message = "INVALID_INPUT: Invalid fields.";
            tool_error_details(id, "INVALID_INPUT", message, field, None)
        } else {
            let result = json!({"isError": false, "content": [{"type": "text", "text": "{}"}], "structuredContent": {}});
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        };
        Ok(Some((reply, Disposition::Continue)))
    }
}

async fn drive_client(client: tokio::io::DuplexStream, requests: Vec<Value>) -> Vec<Value> {
    let (client_r, mut client_w) = tokio::io::split(client);
    let mut client_r = BufReader::new(client_r);
    write_frame(&mut client_w, &json!({"origin": ORIGIN}))
        .await
        .unwrap();
    let mut buf = Vec::new();
    let ready = read_frame_into(&mut client_r, 64 * 1024, &mut buf)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(decode_frame(&ready).unwrap(), json!({"ready": true}));
    let mut replies = Vec::new();
    for request in requests {
        write_frame(&mut client_w, &request).await.unwrap();
        let raw = read_frame_into(&mut client_r, 1024 * 1024, &mut buf)
            .await
            .unwrap()
            .unwrap();
        replies.push(decode_frame(&raw).unwrap());
    }
    client_w.shutdown().await.unwrap();
    drop((client_r, client_w));
    replies
}

/// Serve `host` to a front end that sends `requests` one by one, and collect the replies.
pub async fn run_exchange(host: &mut impl Host, requests: Vec<Value>) -> Vec<Value> {
    let (client, server) = duplex(256 * 1024);
    let (server_r, mut server_w) = tokio::io::split(server);
    let mut server_r = BufReader::new(server_r);
    let (served, replies) = tokio::join!(
        broker::serve(host, ORIGIN, &mut server_r, &mut server_w),
        drive_client(client, requests)
    );
    served.unwrap();
    replies
}
