use super::*;
use checklist_client::commands::{
    mcp::channel::CONVERSATION_PROOF_TOOL, validate_conversation_proof_reply,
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

    fn admit(&mut self, reply: &Value) -> io::Result<()> {
        if reply["result"]["structuredContent"]["proof_accepted"] != true {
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

fn is_proof(request: &Value) -> bool {
    request["method"] == "tools/call" && request["params"]["name"] == CONVERSATION_PROOF_TOOL
}

pub(super) fn decode_stdio_request(frame: &[u8]) -> Result<Value, serde_json::Error> {
    let request: Value = serde_json::from_slice(frame)?;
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
    rpc_error(Value::Null, -32700, "Parse error")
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
    use super::*;
    use checklist_client::commands::mcp::channel::{proof_acceptance, read_value};
    use tokio::{io::AsyncWriteExt, net::UnixStream};

    #[tokio::test]
    async fn mac_supervisor_pending_shim_requires_admission_byte_and_acceptance() {
        check_admission(1, true, true).await;
        check_admission(0, true, false).await;
        check_admission(1, false, false).await;
    }

    async fn check_admission(byte: u8, accepted: bool, expected: bool) {
        let (shim, broker) = UnixStream::pair().unwrap();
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
        let (shim, mut broker) = UnixStream::pair().unwrap();
        let mut channel = Some(Channel::from_verified_stream(shim, "https://proof.test"));
        channel.as_mut().unwrap().pending_proof = true;
        let malformed = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"checklist_conversation_proof","arguments":{"sealed_challenge":"one","sealed_challenge":"two"}}}"#;
        assert!(decode_stdio_request(malformed).is_err());
        assert_eq!(invalid_request(&mut channel)["error"]["code"], -32700);
        assert!(channel.is_none());
        assert_eq!(broker.read(&mut [0]).await.unwrap(), 0);
    }
}
