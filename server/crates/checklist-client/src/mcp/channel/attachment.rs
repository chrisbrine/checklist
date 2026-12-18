use super::{
    LiveBinding,
    source_upload::{admitted_object_command, fixture_transfer_url, object_command},
};
use crate::commands::{BrokerBinding, Error, Session};
use checklist_client_transport::{
    attachment::{self, Broker, Download, HoldRelease},
    command::Admission,
};
use reqwest::{Client, Url};
use serde_json::Value;
use std::io;
use tokio::{net::UnixStream, time::Instant};

#[cfg(test)]
mod range_retry_tests;
#[cfg(test)]
mod receipt_tests;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod tests;

pub(super) fn call(
    binding: &BrokerBinding,
    check: &LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    request: &mut Value,
) -> Option<Download> {
    let broker_reads = matches!(
        binding.binding_scope.as_str(),
        "codex_container" | "claude_container" | "gemini_container"
    ) || check
        .source
        .is_some_and(|source| source.broker_attachment_reads());
    broker_reads.then(|| attachment::prepare(request)).flatten()
}

pub(super) struct BoundObjects<'a, 'b, V>(pub &'a Session, pub &'a mut LiveBinding<'b, V>);

impl<V: AsyncFnMut(bool) -> io::Result<Option<Value>>> Broker for BoundObjects<'_, '_, V> {
    type Cleanup = ReleaseHold;

    fn cleanup(&self) -> ReleaseHold {
        ReleaseHold(self.0.clone())
    }
    fn object_client(&self) -> &Client {
        &self.0.server().clients().object
    }
    fn permits_fixture_url(&self, url: &Url) -> bool {
        fixture_transfer_url(self.0, url)
    }

    async fn verify(&mut self) -> Result<(), Error> {
        self.1.verify().await
    }

    async fn command(&mut self, name: &'static str, args: Value) -> Result<Value, Error> {
        object_command(self.0, &["v1", "commands", name], args, self.1).await
    }

    async fn admit(&mut self) -> Result<Admission, Error> {
        self.1.send(self.0.admit()).await
    }

    async fn admitted_command(
        &mut self,
        name: &'static str,
        args: &Value,
        admission: &Admission,
    ) -> Result<Value, Error> {
        admitted_object_command(self.0, &["v1", "commands", name], args, admission, self.1).await
    }

    fn file(&self, length: u64, deadline: Instant) -> io::Result<(UnixStream, String)> {
        self.1
            .source
            .ok_or_else(unavailable)?
            .attachment_file(length, deadline)
    }

    fn verify_workspace(&self) -> io::Result<()> {
        self.1
            .source
            .ok_or_else(unavailable)?
            .verify_attachment_workspace()
    }
}

/// Releases an attachment hold on the session that took it.
pub(super) struct ReleaseHold(Session);

impl HoldRelease for ReleaseHold {
    async fn release(&self, args: Value) -> Result<Value, Error> {
        let mut live = async |_| Ok(None);
        let mut check = LiveBinding::new(None, &mut live);
        BoundObjects(&self.0, &mut check)
            .command("attachment_read_release", args)
            .await
    }
}

fn unavailable() -> io::Error {
    io::Error::other("FILE_ACCESS_REQUIRED")
}
