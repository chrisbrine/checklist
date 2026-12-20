//! Write each reply and catalog notice to the MCP client (CL-742).
//!
//! A reply write gets its own budget from the moment the reply is ready. A reply to a
//! request that used up its deadline (a timeout reply, or a broker reply that came at the
//! end of the window) still reaches a client that reads a little late, and the shim keeps
//! serving. Only a client that reads nothing for the whole budget ends the shim: a frame
//! that was cut off part way would corrupt every later reply on the same output.

use checklist_client::commands::mcp::channel::write_frame;
use serde_json::{Value, json};
use std::{io, time::Duration};
use tokio::{
    io::AsyncWrite,
    time::{Instant, timeout_at},
};

/// The shortest time a reply write gets, measured from the moment the reply is ready.
pub(super) const REPLY_WRITE_BUDGET: Duration = Duration::from_secs(10);

/// Write `reply` and, when the tool list changed, the `list_changed` notice. The writes
/// may use the rest of the request window, and at least `REPLY_WRITE_BUDGET`.
pub(super) async fn write_replies(
    output: &mut (impl AsyncWrite + Unpin),
    reply: Option<&Value>,
    list_changed: bool,
    request_deadline: Instant,
) -> io::Result<()> {
    let window = (request_deadline, REPLY_WRITE_BUDGET);
    write_within(window, output, reply, list_changed).await
}

async fn write_within(
    (request_deadline, budget): (Instant, Duration),
    output: &mut (impl AsyncWrite + Unpin),
    reply: Option<&Value>,
    list_changed: bool,
) -> io::Result<()> {
    let deadline = request_deadline.max(Instant::now() + budget);
    if let Some(reply) = reply {
        write_before(deadline, output, reply).await?;
    }
    if list_changed {
        let notice = json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"});
        write_before(deadline, output, &notice).await?;
    }
    Ok(())
}

async fn write_before(
    deadline: Instant,
    output: &mut (impl AsyncWrite + Unpin),
    frame: &Value,
) -> io::Result<()> {
    timeout_at(deadline, write_frame(output, frame))
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "the MCP client read no Checklist reply within the reply write budget",
            )
        })?
}

#[cfg(test)]
#[path = "reply_write_tests.rs"]
mod tests;
