use super::*;
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{
    Enrollment,
    mcp::channel::{proof_acceptance, read_frame, serve_pending_proof, write_frame},
};
use serde_json::json;
use std::future::ready;
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    sync::Mutex,
    time::timeout,
};

pub(super) async fn greeting(
    control: &mut (impl AsyncBufRead + Unpin),
    reader: &mut (impl AsyncBufRead + Unpin),
    origin: &str,
) -> io::Result<()> {
    first_ready(control_loss(control), check_origin(reader, origin)).await
}

async fn control_loss(control: &mut (impl AsyncBufRead + Unpin)) -> io::Result<()> {
    control.fill_buf().await?;
    Err(refused())
}

pub(super) async fn admit(
    machine: &Machine,
    control: &mut Control,
    binding: &BrokerBinding,
    target: ConversationProofTarget,
    (reader, writer): (
        &mut (impl AsyncBufRead + Unpin),
        &mut (impl AsyncWrite + Unpin),
    ),
    recheck: impl Fn() -> io::Result<()>,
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
            let mut control = control.lock().await;
            confirm(&mut control, &recheck).await
        },
    )
    .await?;
    exchange(
        control.into_inner(),
        json!({"kind":"admit","recipient":NativeRecipient::enrolled(&enrollment)}),
        json!({"proof_admitted":true}),
    )
    .await?;
    recheck()?;
    timeout(
        Duration::from_secs(2),
        write_frame(writer, &proof_acceptance(reply_id)),
    )
    .await??;
    Ok(enrollment)
}

async fn confirm(control: &mut Control, recheck: impl Fn() -> io::Result<()>) -> io::Result<()> {
    exchange(
        control,
        json!({"kind":"confirm"}),
        json!({"proof_current":true}),
    )
    .await?;
    recheck()?;
    // A complete reply can already be buffered when its supervisor closes.
    first_ready(control_loss(&mut control.input), ready(Ok(()))).await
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

#[cfg(test)]
mod tests;
