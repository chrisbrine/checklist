use super::*;
use crate::commands::ConversationProofTarget;
use std::{
    future::poll_fn,
    pin::{Pin, pin},
    task::{Poll, ready},
};

pub const CONVERSATION_PROOF_TOOL: &str = "checklist_conversation_proof";
const MAX_PENDING_FRAME: usize = 4096;
const MAX_PENDING_REQUESTS: usize = 16;

pub async fn serve_pending_proof(
    machine: &Machine,
    binding: &BrokerBinding,
    target: ConversationProofTarget,
    (reader, writer): (
        &mut (impl AsyncBufRead + Unpin),
        &mut (impl AsyncWrite + Unpin),
    ),
    deliver: impl AsyncFnOnce(&str) -> io::Result<()>,
    recheck: impl AsyncFnOnce() -> io::Result<()>,
) -> io::Result<(Value, Enrollment)> {
    let pending = machine
        .issue_conversation_proof(binding, target)
        .await
        .map_err(io::Error::other)?;
    let deadline = pending.deadline();
    timeout_at(deadline, async {
        write_frame(writer, &json!({"ready":true})).await?;
        let request = wait_for_proof(reader, writer, pending.sealed_challenge(), deliver).await?;
        finish_while_idle(
            reader,
            machine.finish_conversation_proof(pending, &request, recheck),
        )
        .await
    })
    .await?
}

async fn finish_while_idle<T>(
    reader: &mut (impl AsyncBufRead + Unpin),
    finish: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    let mut finish = pin!(finish);
    // Channel activity, including EOF, takes priority over proof completion.
    poll_fn(|cx| {
        drop(ready!(tokio::task::coop::poll_proceed(cx)));
        if Pin::new(&mut *reader).poll_fill_buf(cx).is_ready() {
            return Poll::Ready(Err(pending_closed()));
        }
        finish.as_mut().poll(cx)
    })
    .await
}

async fn wait_for_proof(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    sealed_challenge: &str,
    deliver: impl AsyncFnOnce(&str) -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    let mut deliver = Some(deliver);
    for _ in 0..MAX_PENDING_REQUESTS {
        let frame = read_frame(reader, MAX_PENDING_FRAME)
            .await?
            .ok_or_else(pending_closed)?;
        let request = decode_frame(&frame)?;
        if request["jsonrpc"] != "2.0"
            || !(request["id"].is_string() || request["id"].is_i64() || request["id"].is_u64())
        {
            return Err(pending_closed());
        }
        if request["method"] == "tools/list" {
            write_frame(writer, &proof_catalog(request["id"].clone())).await?;
            deliver_once(deliver.take(), sealed_challenge).await?;
            continue;
        }
        if request["method"] == "tools/call" && request["params"]["name"] == CONVERSATION_PROOF_TOOL
        {
            return deliver
                .is_none()
                .then_some(frame)
                .ok_or_else(pending_closed);
        }
        write_frame(writer, &reject_pending(request["id"].clone())).await?;
    }
    Err(pending_closed())
}

async fn deliver_once(
    deliver: Option<impl AsyncFnOnce(&str) -> io::Result<()>>,
    sealed_challenge: &str,
) -> io::Result<()> {
    if let Some(deliver) = deliver {
        deliver(sealed_challenge).await?;
    }
    Ok(())
}

fn pending_closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "pending conversation proof closed",
    )
}

fn proof_catalog(id: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{
        "name":CONVERSATION_PROOF_TOOL,
        "description":"Return the sealed challenge from Checklist on this conversation.",
        "inputSchema":{"type":"object","properties":{"sealed_challenge":{"type":"string"}},
        "required":["sealed_challenge"],"additionalProperties":false}
    }]}})
}

fn reject_pending(id: Value) -> Value {
    super::tool_error(
        id,
        "NOT_AUTHORIZED",
        "The conversation has not completed proof.",
        None,
    )
}

pub fn proof_acceptance(id: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"isError":false,
        "content":[{"type":"text","text":"Conversation proof accepted."}],
        "structuredContent":{"proof_accepted":true}}})
}

pub async fn serve_proven_channel(
    machine: &mut Machine,
    enrolled: Enrollment,
    (reader, writer): (
        &mut (impl AsyncBufRead + Unpin),
        &mut (impl AsyncWrite + Unpin),
    ),
    mut verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    options: ChannelOptions<'_>,
) -> io::Result<()> {
    let mut io = BrokerIo {
        reader,
        writer,
        buffer: Vec::new(),
    };
    serve_admitted(
        machine,
        enrolled,
        &mut io,
        &mut async |reenroll| {
            if reenroll {
                return Err(io::Error::other(
                    "native delivery proof must be repeated on a fresh channel",
                ));
            }
            verify_binding(false).await
        },
        options,
    )
    .await
}

pub(super) fn reject_after_enrollment(request: &Value) -> Option<Value> {
    (request["method"] == "tools/call" && request["params"]["name"] == CONVERSATION_PROOF_TOOL)
        .then(|| {
            super::tool_error(
                request["id"].clone(),
                "NOT_AUTHORIZED",
                "Conversation proof is available only on an authorized pending channel.",
                None,
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enrolled_channel_refuses_the_reserved_proof_tool() {
        let mut request = json!({"jsonrpc":"2.0","id":19,"method":"tools/call","params":{
            "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":"from transcript"}
        }});
        let response = reject_after_enrollment(&request).unwrap();
        assert_eq!(response["id"], 19);
        assert_eq!(
            response["result"]["structuredContent"]["error"]["code"],
            "NOT_AUTHORIZED"
        );
        assert!(
            response["result"]["structuredContent"]
                .get("command_id")
                .is_none()
        );
        request["params"]["name"] = json!("message_ack");
        assert!(reject_after_enrollment(&request).is_none());
    }
}

#[cfg(test)]
mod pending_tests {
    use super::*;
    use tokio::{io::BufReader, net::UnixStream};

    #[tokio::test]
    async fn pending_catalog_and_fixed_delivery_are_the_only_paths_to_proof() {
        let frame = timeout(Duration::from_secs(2), exchange_fixture())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decode_frame(&frame).unwrap(), proof_call());
    }

    async fn exchange_fixture() -> io::Result<Vec<u8>> {
        let (broker, shim) = UnixStream::pair().unwrap();
        let (read, mut write) = broker.into_split();
        let mut read = BufReader::new(read);
        let server = wait_for_proof(&mut read, &mut write, "fixture", assert_delivery);
        let (frame, ()) = tokio::join!(server, request_fixture(shim));
        frame
    }

    async fn assert_delivery(sealed: &str) -> io::Result<()> {
        assert_eq!(sealed, "fixture");
        Ok(())
    }

    async fn request_fixture(shim: UnixStream) {
        let mut shim = BufReader::new(shim);
        write_frame(
            &mut shim,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"message_send"}}),
        )
        .await
        .unwrap();
        let refused = read_value(&mut shim).await.unwrap();
        assert_eq!(
            refused["result"]["structuredContent"]["error"]["code"],
            "NOT_AUTHORIZED"
        );
        write_frame(
            &mut shim,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        )
        .await
        .unwrap();
        let tools = read_value(&mut shim).await.unwrap();
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(tools["result"]["tools"][0]["name"], CONVERSATION_PROOF_TOOL);
        write_frame(&mut shim, &proof_call()).await.unwrap();
    }

    #[tokio::test]
    async fn pending_proof_before_delivery_and_eof_fail_closed() {
        let bytes = serde_json::to_vec(&proof_call()).unwrap();
        let early = [bytes.as_slice(), b"\n"].concat();
        assert_closed(&early).await;
        assert_closed(b"").await;
    }

    async fn assert_closed(mut raw: &[u8]) {
        let result = wait_for_proof(&mut raw, &mut tokio::io::sink(), "fixture", async |_| {
            panic!("no catalog before delivery")
        })
        .await;
        assert!(result.is_err());
    }

    fn proof_call() -> Value {
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":"fixture"}
        }})
    }
}
