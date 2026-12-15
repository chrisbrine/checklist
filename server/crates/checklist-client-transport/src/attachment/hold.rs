use super::{
    Broker, HoldRelease, RELEASE_BUDGET, Result,
    refusal::{Refusal, classify_client_error},
};
use crate::{Error, command::canonical_id};
use serde_json::{Value, json};
use std::sync::LazyLock;
use tokio::{runtime::Runtime, sync::Semaphore, time::timeout};

static CLEANUP: LazyLock<Option<Runtime>> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .ok()
});
static CLEANUP_LIMIT: Semaphore = Semaphore::const_new(16);

/// The cleanup carries only the enrolled bearer and a hold returned by the service.
/// It survives a channel disconnect. Server authority and hold expiry still apply.
pub(super) struct Hold<C: HoldRelease> {
    cleanup: Option<C>,
    project: String,
    id: Option<String>,
}

impl<C: HoldRelease> Hold<C> {
    pub(super) fn new(cleanup: C, project: &str, data: &Value) -> Result<Self> {
        let id = data["read_hold_id"]
            .as_str()
            .filter(|id| canonical_id(id).is_ok())
            .ok_or_else(|| {
                Refusal::malformed("hold", "read_hold_id", "absent or not a canonical hold ID")
            })?;
        Ok(Self {
            cleanup: Some(cleanup),
            project: project.to_owned(),
            id: Some(id.to_owned()),
        })
    }

    pub(super) async fn close(mut self, broker: &mut impl Broker) -> Result<()> {
        let id = self.id.as_deref().expect("open hold");
        close(
            id,
            broker.command("attachment_read_release", args(&self.project, id)),
        )
        .await?;
        self.id = None;
        Ok(())
    }
}

impl<C: HoldRelease> Drop for Hold<C> {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else { return };
        let Ok(slot) = CLEANUP_LIMIT.try_acquire() else {
            return;
        };
        let Some(runtime) = CLEANUP.as_ref() else {
            return;
        };
        let cleanup = self.cleanup.take().expect("active hold cleanup");
        let project = std::mem::take(&mut self.project);
        runtime.spawn(async move {
            let _slot = slot;
            // The native channel may be gone. The API still checks the original holder
            // and current grant. This path cannot sign or request a new read lease.
            let _ = close(&id, cleanup.release(args(&project, &id))).await;
        });
    }
}

fn args(project: &str, id: &str) -> Value {
    json!({"project_id":project,"read_hold_id":id})
}

async fn close(
    id: &str,
    request: impl Future<Output = std::result::Result<Value, Error>>,
) -> Result<()> {
    match timeout(RELEASE_BUDGET, request).await {
        Err(_) => Err(Refusal::hold_release("timeout", None, None, None)),
        Ok(Err(error)) => {
            let (kind, status) = classify_client_error(&error);
            Err(Refusal::hold_release(kind, status, None, None))
        }
        Ok(Ok(reply)) => check_release_reply(id, &reply),
    }
}

fn check_release_reply(id: &str, reply: &Value) -> Result<()> {
    if reply["command_outcome"] == "succeeded" && reply["data"]["read_hold_id"] == id {
        return Ok(());
    }
    let error_code = reply["error"]["code"].as_str();
    let http_status = reply["error"]["http_status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok());
    let outcome = reply["command_outcome"].as_str();
    let kind = if error_code.is_some() {
        "server_refusal"
    } else {
        "unexpected_reply"
    };
    Err(Refusal::hold_release(
        kind,
        http_status,
        error_code,
        outcome,
    ))
}

#[cfg(test)]
#[test]
fn hold_release_sanitizes_unsafe_error_codes_and_outcomes() {
    let refusal = Refusal::hold_release(
        "server_refusal",
        Some(503),
        Some("https://secret.invalid?sig=abc"),
        Some("weird"),
    );
    assert!(refusal.details.get("error_code").is_none());
    assert!(refusal.details.get("command_outcome").is_none());
    let wired = refusal.reply(json!(1), json!("lease-cmd-1"));
    let details = &wired["result"]["structuredContent"]["error"]["details"];
    assert_eq!(details["lease_command_id"], "lease-cmd-1");
    assert_eq!(details["stage"], "hold_release");
    assert_eq!(details["http_status"], 503);
}
