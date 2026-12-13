//! Later range leases of a read over one range, replayed like the first lease.

use super::*;
use crate::{
    command::Admission,
    transfer_commit::{AttachmentRetry, unavailable_lease},
};
use tokio::time::Instant;

/// Request a later range lease. A stored lease whose transfer could not be
/// signed is replayed under the same admitted command ID, as for the first.
pub(super) async fn send(
    broker: &mut impl Broker,
    args: &Value,
    deadline: Instant,
) -> Result<Value> {
    let admission = broker.admit().await.map_err(|_| LEASE_REFUSED)?;
    let mut reply = send_lease(broker, args, &admission).await?;
    let mut retry = AttachmentRetry::read(deadline);
    while unavailable_lease(&reply, admission.command_id) && retry.ready().await {
        reply = send_lease(broker, args, &admission).await?;
    }
    Ok(reply)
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
