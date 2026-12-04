use super::*;
use checklist_client::commands::{
    Enrollment,
    mcp::channel::{proof_acceptance, read_frame, serve_pending_proof, write_frame},
};
use serde_json::json;
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    sync::Mutex,
    time::timeout,
};

pub(super) async fn admit(
    machine: &Machine,
    control: &mut Control,
    binding: &BrokerBinding,
    target: ConversationProofTarget,
    (reader, writer): (
        &mut (impl AsyncBufRead + Unpin),
        &mut (impl AsyncWrite + Unpin),
    ),
) -> io::Result<Enrollment> {
    let attempt = target.delivery_attempt;
    let control = Mutex::new(control);
    let (reply_id, enrollment) = serve_pending_proof(
        machine,
        binding,
        target,
        (reader, writer),
        async |sealed| {
            exchange(
                *control.lock().await,
                json!({"kind":"deliver","sealed_challenge":sealed,"attempt":attempt}),
                json!({"proof_delivery":"transport_written"}),
            )
            .await
        },
        async || {
            exchange(
                *control.lock().await,
                json!({"kind":"confirm"}),
                json!({"proof_current":true}),
            )
            .await
        },
    )
    .await?;
    exchange(
        control.into_inner(),
        json!({"kind":"admit"}),
        json!({"proof_admitted":true}),
    )
    .await?;
    timeout(
        Duration::from_secs(2),
        write_frame(writer, &proof_acceptance(reply_id)),
    )
    .await??;
    Ok(enrollment)
}

async fn exchange(control: &mut Control, request: Value, expected: Value) -> io::Result<()> {
    timeout(Duration::from_secs(6), async {
        write_frame(&mut control.output, &request).await?;
        let frame = read_frame(&mut control.input, 256)
            .await?
            .ok_or_else(refused)?;
        if serde_json::from_slice::<Value>(&frame).map_err(io::Error::other)? != expected {
            return Err(refused());
        }
        Ok(())
    })
    .await?
}
