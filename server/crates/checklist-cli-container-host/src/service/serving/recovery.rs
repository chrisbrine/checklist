//! The broker connections of one admitted container channel (CL-742).
//!
//! The shim front end and the broker talk over a socket pair in this process. When the
//! front end loses an exchange (a broker reply that came too late, or a broken pair), it
//! drops its end and takes a new pair before its next call, and the broker serves the
//! newest pair once it finished the old one (`shim::container::serve_channel`). A
//! new connection starts with no enrollment, so its first call rechecks the channel,
//! proves its conversation and enrolls again (resuming the cached enrollment) before any
//! dispatch. The channel ends with a connection only when the host no longer `recovers`,
//! because a recheck latched a refusal; the front end still delivers that refusal.

use crate::broker::{self, Host};
use std::io;
use tokio::{io::BufReader, net::UnixStream};

/// Serve one broker connection; true when the channel may go on with a new one.
pub(super) async fn serve_once(
    host: &mut impl Host,
    origin: &str,
    connection: UnixStream,
) -> io::Result<bool> {
    let (reader, mut writer) = connection.into_split();
    let mut reader = BufReader::new(reader);
    let served = broker::serve(host, origin, &mut reader, &mut writer).await;
    if !host.recovers() {
        return served.map(|()| false);
    }
    if let Err(error) = served {
        eprintln!(
            "checklist-container-host: broker connection ended ({error}); the next call connects again"
        );
    }
    Ok(true)
}
