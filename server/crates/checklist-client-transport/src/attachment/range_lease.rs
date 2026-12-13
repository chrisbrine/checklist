//! Later range leases of a read over one range, replayed like the first lease.

use super::*;
use crate::{
    command::Admission,
    transfer_commit::{AttachmentRetry, unavailable_lease},
};
use tokio::time::Instant;

impl Download {
    /// Acquire a later range lease. A stored lease whose transfer could not be
    /// signed is replayed under the same admitted command ID, as for the first.
    pub(in crate::attachment) async fn acquire(
        &self,
        broker: &mut impl Broker,
        (offset, length): (u64, u64),
        exact: &Lease,
        deadline: Instant,
    ) -> Result<Value> {
        let args = json!({
            "project_id":self.project, "attachment_id":self.attachment,
            "representation":exact.representation, "offset":offset, "length":length,
            "object_version":exact.object_version
        });
        let admission = broker.admit().await.map_err(|_| LEASE_REFUSED)?;
        let mut reply = send_lease(broker, &args, &admission).await?;
        let mut retry = AttachmentRetry::read(deadline);
        while unavailable_lease(&reply, admission.command_id) && retry.ready().await {
            reply = send_lease(broker, &args, &admission).await?;
        }
        // A refusal can carry a succeeded command outcome (an unavailable receipt
        // projection). It is a refused lease, never lease data.
        if reply["command_outcome"] != "succeeded" || reply.get("error").is_some() {
            return Err(Refusal {
                code: LEASE_REFUSED,
                details: json!({"server_error":reply["error"]["code"],
                    "command_id":reply["command_id"]}),
            });
        }
        Ok(std::mem::take(&mut reply["data"]))
    }
}

async fn send_lease(
    broker: &mut impl Broker,
    args: &Value,
    admission: &Admission,
) -> Result<Value> {
    broker
        .admitted_command("attachment_read", args, admission)
        .await
        .map_err(|_| LEASE_REFUSED.into())
}
