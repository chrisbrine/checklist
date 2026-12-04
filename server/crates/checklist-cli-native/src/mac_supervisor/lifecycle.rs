use checklist_client::commands::{
    BrokerBinding,
    mcp::channel::{read_frame, write_frame},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{future::Future, io, time::Duration};
use tokio::{
    io::BufReader,
    net::UnixStream,
    time::{Instant, timeout_at},
};

const VERIFY_BUDGET: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verify {
    verify_binding: bool,
    reenroll: bool,
}

/// EOF ends local access. It carries no independent process and protected
/// registry observations, so it can never report confirmed native closure.
pub(super) async fn control<F: Future<Output = io::Result<Value>>>(
    socket: UnixStream,
    binding: &BrokerBinding,
    credentials: impl Fn() -> F,
    verify: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    let (reader, mut writer) = socket.into_split();
    let mut reader = BufReader::new(reader);
    while let Some(bytes) = read_frame(&mut reader, 256).await? {
        let deadline = Instant::now() + VERIFY_BUDGET;
        timeout_at(deadline, async {
            let check = serde_json::from_slice::<Verify>(&bytes).map_err(io::Error::other)?;
            if !check.verify_binding {
                return Err(io::Error::other(
                    "unsupported Mac supervisor control request",
                ));
            }
            verify()?;
            let mut reply = json!({"verified_binding":binding});
            if check.reenroll {
                reply["machine_credentials"] = credentials().await?;
                verify()?;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("Mac supervisor verification expired"));
            }
            write_frame(&mut writer, &reply).await
        })
        .await??;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
