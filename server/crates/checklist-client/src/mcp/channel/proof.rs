use super::*;
use crate::commands::ConversationProofTarget;
use checklist_client_transport::frames::while_shim_idle;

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
    recheck: impl AsyncFn() -> io::Result<()>,
) -> io::Result<(Value, Enrollment)> {
    let pending = while_shim_idle(
        reader,
        machine.issue_conversation_proof(binding, target, &recheck),
    )
    .await
    .ok_or_else(pending_closed)??;
    let deadline = pending.deadline();
    timeout_at(deadline, async {
        write_frame(writer, &json!({"ready":true})).await?;
        let request = wait_for_proof(reader, writer, pending.sealed_challenge(), deliver).await?;
        while_shim_idle(
            reader,
            machine.finish_conversation_proof(pending, &request, recheck),
        )
        .await
        .ok_or_else(pending_closed)?
    })
    .await?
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

pub fn proof_catalog(id: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{
        "name":CONVERSATION_PROOF_TOOL,
        "description":"Link this conversation to Checklist. Checklist, the MCP server that offers this tool, sends this conversation a message named \"Checklist\" with a one-time sealed challenge. Call this tool at once with that exact value. The value goes back only to Checklist on this machine. The tool runs nothing else. The other Checklist tools appear after the link.",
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
    let mut io = BrokerIo::new(reader, writer);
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
#[path = "proof_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "proof_pending_tests.rs"]
mod pending_tests;
