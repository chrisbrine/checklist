use super::{Broker, HoldRelease, RELEASE_BUDGET, Result, refusal::Refusal};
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
    let reply = timeout(RELEASE_BUDGET, request)
        .await
        .ok()
        .and_then(|result| result.ok());
    if !reply.is_some_and(|reply| {
        reply["command_outcome"] == "succeeded" && reply["data"]["read_hold_id"] == id
    }) {
        return Err("ATTACHMENT_HOLD_RELEASE_FAILED".into());
    }
    Ok(())
}
