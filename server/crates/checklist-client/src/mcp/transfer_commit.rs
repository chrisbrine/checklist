use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

pub(super) const IN_FLIGHT: &str = "OBJECT_TRANSFER_IN_FLIGHT";
const REPLY_MARGIN: Duration = Duration::from_secs(2);
const FIRST_DELAY: Duration = Duration::from_millis(50);
const MAX_DELAY: Duration = Duration::from_millis(800);

pub(super) fn in_flight(data: &Value, command: Uuid) -> bool {
    data["command_outcome"] == "unknown"
        && data["command_id"] == json!(command)
        && data["error"]["code"] == IN_FLIGHT
}

pub(super) struct CommitRetry {
    pub(super) cutoff: Instant,
    delay: Duration,
}

impl CommitRetry {
    pub(super) fn new(deadline: Instant) -> Self {
        Self {
            cutoff: deadline - REPLY_MARGIN,
            delay: FIRST_DELAY,
        }
    }

    pub(super) async fn ready(&mut self) -> bool {
        let next = Instant::now() + self.delay;
        if next >= self.cutoff {
            return false;
        }
        sleep_until(next).await;
        self.delay = (self.delay * 2).min(MAX_DELAY);
        Instant::now() < self.cutoff
    }
}
