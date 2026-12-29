use super::*;
use checklist_client::commands::{
    mcp::{channel::CONVERSATION_PROOF_TOOL, decode_mcp_request},
    validate_conversation_proof_reply,
};
use std::{
    future::{pending, poll_fn},
    pin::pin,
    task::{Poll, ready},
};
use tokio::io::AsyncReadExt;

impl Channel {
    pub(super) async fn pending_exchange(
        &mut self,
        request: &Value,
        deadline: Instant,
        mut stdio: Option<&mut StdioInput>,
    ) -> io::Result<(Option<Value>, bool)> {
        let id = &request["id"];
        let exchange = async {
            self.handshake(&mut None, id).await?;
            self.exchange_pending_request(request).await
        };
        let reply = timeout_at(
            deadline,
            exchange_while_pending(listen_stdio(&mut stdio, Some(id), true), exchange),
        )
        .await??;
        Ok((Some(reply), false))
    }

    async fn exchange_pending_request(&mut self, request: &Value) -> io::Result<Value> {
        write_frame(&mut self.output, request).await?;
        let proof = is_proof(request);
        if proof && self.input.read_u8().await? != 1 {
            return Err(proof_refused());
        }
        let reply = self.read().await?;
        if reply["jsonrpc"] != "2.0" || reply["id"] != request["id"] {
            return Err(proof_refused());
        }
        if proof {
            self.admit(&reply)?;
        }
        Ok(reply)
    }

    pub(super) fn observe_shared_proof(
        &mut self,
        request: &Value,
        reply: &io::Result<Option<Value>>,
    ) {
        if self.challenge_proof
            && is_proof(request)
            && matches!(reply, Ok(Some(reply)) if accepted(reply))
        {
            self.refresh_catalog = true;
        }
    }

    fn admit(&mut self, reply: &Value) -> io::Result<()> {
        if !accepted(reply) {
            return Err(proof_refused());
        }
        self.pending_proof = false;
        self.refresh_catalog = true;
        Ok(())
    }
}

async fn exchange_while_pending(
    listen: impl Future<Output = io::Result<()>>,
    exchange: impl Future<Output = io::Result<Value>>,
) -> io::Result<Value> {
    let mut listen = pin!(listen);
    let mut exchange = pin!(exchange);
    // Input closure and cancellation take priority over the broker reply.
    poll_fn(|cx| {
        drop(ready!(tokio::task::coop::poll_proceed(cx)));
        if let Poll::Ready(result) = listen.as_mut().poll(cx) {
            return Poll::Ready(result.and_then(|()| Err(proof_refused())));
        }
        exchange.as_mut().poll(cx)
    })
    .await
}

fn proof_refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Mac conversation proof refused",
    )
}

pub(super) fn is_proof(request: &Value) -> bool {
    request["method"] == "tools/call" && request["params"]["name"] == CONVERSATION_PROOF_TOOL
}

pub(super) fn accepted(reply: &Value) -> bool {
    reply["result"]["structuredContent"]["proof_accepted"] == true
}

pub(super) fn decode_stdio_request(frame: &[u8], shared: bool) -> Result<Value, serde_json::Error> {
    let request = decode_mcp_request(frame)?;
    if shared {
        let _ = checklist_client::commands::mcp::host_thread(frame)?;
    }
    if is_proof(&request) {
        validate_conversation_proof_reply(frame).map_err(serde::de::Error::custom)?;
    }
    Ok(request)
}

pub(super) fn invalid_request(channel: &mut Option<Channel>) -> Value {
    if channel
        .as_ref()
        .is_some_and(|channel| channel.pending_proof)
    {
        *channel = None;
    }
    checklist_client::commands::mcp::rpc_error(Value::Null, -32700, "Parse error")
}

// Keep pipelined requests in order, with their original arrival deadlines.
// A partial frame survives when the broker branch wins the select.
pub(super) async fn listen(
    stdio: &mut Option<&mut StdioInput>,
    id: Option<&Value>,
) -> io::Result<()> {
    listen_stdio(stdio, id, false).await
}

async fn listen_stdio(
    stdio: &mut Option<&mut StdioInput>,
    id: Option<&Value>,
    pending_proof: bool,
) -> io::Result<()> {
    let Some(stdio) = stdio else {
        return pending().await;
    };
    loop {
        tokio::task::consume_budget().await;
        let Some(request) = stdio.read().await? else {
            return ended_input(pending_proof).await;
        };
        if pending_proof && request.value.is_err() {
            return Err(proof_refused());
        }
        if process_input(stdio, request, id)? {
            return Ok(());
        }
    }
}

async fn ended_input(pending_proof: bool) -> io::Result<()> {
    if pending_proof {
        return Err(proof_refused());
    }
    pending().await
}

impl StdioInput {
    pub(super) async fn read(&mut self) -> io::Result<Option<Request>> {
        Ok(
            read_frame_into(&mut self.reader, MAX_MCP_REQUEST_BYTES, &mut self.buffer)
                .await?
                .map(|frame| Request {
                    arrived: Instant::now(),
                    value: decode_stdio_request(&frame, self.policy.shared_proof),
                    bytes: frame.len(),
                    refusal: None,
                }),
        )
    }

    pub(super) fn cancel_notification(&mut self, notification: &Value, id: Option<&Value>) -> bool {
        let Some(target) = cancellation(notification) else {
            return false;
        };
        if Some(target) == id {
            return true;
        }
        self.proofs.cancel(target);
        self.queued
            .retain(|queued| keep_request(queued, target, &mut self.queued_bytes));
        false
    }
}

pub(super) fn keep_request(queued: &Request, target: &Value, bytes: &mut usize) -> bool {
    let cancelled = queued
        .value
        .as_ref()
        .is_ok_and(|value| value["method"] != "initialize" && value.get("id") == Some(target));
    *bytes -= usize::from(cancelled) * queued.bytes;
    !cancelled
}

pub(super) fn notification(request: &Request) -> Option<&Value> {
    request.value.as_ref().ok().filter(|value| {
        value["jsonrpc"] == "2.0"
            && value.get("id").is_none()
            && value["method"]
                .as_str()
                .is_some_and(|method| !method.is_empty())
    })
}

fn cancellation(notification: &Value) -> Option<&Value> {
    if notification["method"] == "notifications/cancelled" {
        notification["params"].get("requestId")
    } else {
        None
    }
}

fn process_input(stdio: &mut StdioInput, request: Request, id: Option<&Value>) -> io::Result<bool> {
    if let Some(notification) = notification(&request) {
        return Ok(stdio.cancel_notification(notification, id));
    }
    if stdio.queued.len() == MAX_QUEUED || stdio.queued_bytes + request.bytes > FRAME_BYTES {
        return Err(io::Error::other("too many pending Checklist requests"));
    }
    stdio.queued_bytes += request.bytes;
    stdio.queued.push_back(request);
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::stream::stream_pair;
    use super::*;
    use checklist_client::commands::mcp::{
        MCP_JSON_NODE_BYTES, MESSAGE_MCP_REQUEST_BYTES, ORDINARY_MCP_DECODE_BYTES,
        ORDINARY_MCP_REQUEST_BYTES,
        channel::{proof_acceptance, read_value},
    };
    use tokio::io::AsyncWriteExt;

    fn attachment_frame(metadata: Value) -> Value {
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
            "name":"attachment_add","arguments":{"path":"fixture.txt"},"_meta":metadata
        }})
    }

    #[test]
    fn stdio_mcp_rejects_over_depth_attachment_metadata() {
        let mut nested = json!("literal brackets: [} and escaped quote: \" ");
        for _ in 0..61 {
            nested = json!([nested]);
        }
        let valid = attachment_frame(json!({"fixture":nested}));
        assert!(decode_stdio_request(&serde_json::to_vec(&valid).unwrap(), false).is_ok());
        let invalid = attachment_frame(json!({"fixture":[nested]}));
        assert!(decode_stdio_request(&serde_json::to_vec(&invalid).unwrap(), false).is_err());
    }

    #[test]
    fn stdio_mcp_rejects_over_size_attachment_metadata() {
        let mut frame = serde_json::to_vec(&attachment_frame(json!({"fixture":""}))).unwrap();
        frame.resize(ORDINARY_MCP_REQUEST_BYTES, b' ');
        assert!(decode_stdio_request(&frame, false).is_ok());
        frame.push(b' ');
        assert!(decode_stdio_request(&frame, false).is_err());
    }

    // The server's /mcp route allows these claim and transfer tools 4 MiB.
    const TRANSFER_TOOLS: [&str; 10] = [
        "work_claim",
        "work_checkpoint",
        "work_scope_adjust",
        "work_takeover",
        "work_delegate",
        "work_handoff_offer",
        "work_handoff_accept",
        "work_child_accept",
        "batch_prepare",
        "batch_claim",
    ];

    #[test]
    fn stdio_mcp_forwards_transfer_tools_up_to_the_server_frame() {
        for name in TRANSFER_TOOLS {
            assert_frame_limit("tools/call", name, MAX_MCP_REQUEST_BYTES);
        }
        assert_frame_limit("tools/call", "work_submit", ORDINARY_MCP_REQUEST_BYTES);
        assert_frame_limit("tools/list", "work_claim", ORDINARY_MCP_REQUEST_BYTES);
    }

    fn assert_frame_limit(method: &str, name: &str, limit: usize) {
        let mut request = serde_json::to_vec(&json!({
            "jsonrpc":"2.0","id":1,"method":method,"params":{"name":name}
        }))
        .unwrap();
        request.resize(limit, b' ');
        assert!(
            decode_stdio_request(&request, false).is_ok(),
            "{method} {name}"
        );
        request.push(b' ');
        assert!(
            decode_stdio_request(&request, false).is_err(),
            "{method} {name}"
        );
    }

    #[test]
    fn stdio_mcp_respects_each_frame_budget() {
        for (method, name, limit) in [
            (
                "tools/call",
                "project_icon_import",
                ORDINARY_MCP_REQUEST_BYTES,
            ),
            ("tools/call", "review_record", MAX_MCP_REQUEST_BYTES),
            ("tools/call", "review_draft_save", MAX_MCP_REQUEST_BYTES),
            ("tools/call", "batch_review_record", MAX_MCP_REQUEST_BYTES),
            ("tools/call", "message_send", MESSAGE_MCP_REQUEST_BYTES),
            ("tools/list", "", ORDINARY_MCP_REQUEST_BYTES),
        ] {
            assert_frame_limit(method, name, limit);
        }
    }

    #[test]
    fn stdio_mcp_refuses_decoded_metadata_over_the_ordinary_budget() {
        let base_nodes = 19usize;
        let items = (ORDINARY_MCP_DECODE_BYTES / (MCP_JSON_NODE_BYTES + 8)) - base_nodes - 4;
        let mut frame =
            serde_json::to_vec(&attachment_frame(json!({"fixture": vec![0; items]}))).unwrap();
        let charge = frame.len() * 4 + (base_nodes + items) * MCP_JSON_NODE_BYTES;
        frame.resize(frame.len() + (ORDINARY_MCP_DECODE_BYTES - charge) / 4, b' ');
        assert!(frame.len() < ORDINARY_MCP_REQUEST_BYTES);
        assert!(decode_stdio_request(&frame, false).is_ok());
        frame.push(b' ');
        assert!(frame.len() < ORDINARY_MCP_REQUEST_BYTES);
        assert!(decode_stdio_request(&frame, false).is_err());
    }

    #[tokio::test]
    async fn mac_supervisor_pending_shim_requires_admission_byte_and_acceptance() {
        check_admission(1, true, true).await;
        check_admission(0, true, false).await;
        check_admission(1, false, false).await;
    }

    async fn check_admission(byte: u8, accepted: bool, expected: bool) {
        let (shim, broker) = stream_pair().unwrap();
        let mut shim = Channel::from_verified_stream(shim, "https://proof.test");
        shim.pending_proof = true;
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":"fixture"}}});
        let reply = async {
            let mut broker = BufReader::new(broker);
            assert_eq!(
                read_value(&mut broker).await.unwrap(),
                json!({"origin":"https://proof.test"})
            );
            write_frame(&mut broker, &json!({"ready":true}))
                .await
                .unwrap();
            assert_eq!(read_value(&mut broker).await.unwrap(), request);
            broker.write_u8(byte).await.unwrap();
            let mut response = proof_acceptance(json!(1));
            response["result"]["structuredContent"]["proof_accepted"] = json!(accepted);
            write_frame(&mut broker, &response).await.unwrap();
        };
        let (result, ()) = tokio::join!(
            shim.pending_exchange(&request, Instant::now() + Duration::from_secs(2), None),
            reply,
        );
        assert_eq!(result.is_ok(), expected);
        assert_eq!(shim.pending_proof, !expected);
        assert_eq!(shim.refresh_catalog, expected);
    }

    #[tokio::test]
    async fn malformed_proof_closes_pending_shim_before_any_second_reply() {
        let (shim, mut broker) = stream_pair().unwrap();
        let mut channel = Some(Channel::from_verified_stream(shim, "https://proof.test"));
        channel.as_mut().unwrap().pending_proof = true;
        let malformed = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"checklist_conversation_proof","arguments":{"sealed_challenge":"one","sealed_challenge":"two"}}}"#;
        assert!(decode_stdio_request(malformed, false).is_err());
        assert_eq!(invalid_request(&mut channel)["error"]["code"], -32700);
        assert!(channel.is_none());
        assert_eq!(broker.read(&mut [0]).await.unwrap(), 0);
    }
}
