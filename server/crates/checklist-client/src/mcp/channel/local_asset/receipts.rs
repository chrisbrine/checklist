//! Channel-local staged attachment and icon receipts for exact replay.

use super::{CaptureFailure, invalid_field};
use crate::commands::{Digest, Error};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

const RECEIPTS: usize = 64;
const REPLAY_WINDOW: Duration = Duration::from_secs(300);

/// A command ID that belongs to a call with other arguments.
pub(in crate::commands::mcp::channel) fn other_call() -> CaptureFailure {
    invalid_field("command_id", "the ID of this exact call, or omit it for a new command")
}

#[derive(Clone, Default)]
pub(crate) struct StageReceipts(Arc<Mutex<VecDeque<StageReceipt>>>);

struct StageReceipt {
    command: Uuid,
    basis: Digest,
    args: Value,
    expires_at: Instant,
}

impl StageReceipts {
    pub(in crate::commands::mcp::channel) fn is_empty(&self) -> bool {
        self.0.lock().is_ok_and(|queue| queue.is_empty())
    }

    pub(in crate::commands::mcp::channel) fn prune(&self) {
        let now = Instant::now();
        if let Ok(mut queue) = self.0.lock() {
            queue.retain(|stage| stage.expires_at > now);
        }
    }

    #[cfg(test)]
    pub(super) fn expire_for_test(&self) {
        let now = Instant::now();
        for stage in &mut *self.0.lock().expect("local command stage lock") {
            stage.expires_at = now;
        }
    }

    pub(super) fn remember(&self, command: Option<Uuid>, basis: Digest, mut args: Value) {
        let Some(command) = command else {
            return;
        };
        args.as_object_mut()
            .expect("normalized asset arguments")
            .remove("command_id");
        let now = Instant::now();
        let mut queue = self.0.lock().expect("local command stage lock");
        queue.retain(|stage| stage.expires_at > now);
        if queue.iter().any(|stage| stage.command == command) {
            return;
        }
        if queue.len() == RECEIPTS {
            queue.pop_front();
        }
        queue.push_back(StageReceipt {
            command,
            basis,
            args,
            expires_at: now + REPLAY_WINDOW,
        });
    }

    pub(super) fn restore(&self, command: Uuid, basis: Digest) -> Result<Value, CaptureFailure> {
        let now = Instant::now();
        let mut queue = self.0.lock().expect("local command stage lock");
        queue.retain(|stage| stage.expires_at > now);
        let record = queue
            .iter()
            .find(|stage| stage.command == command)
            .ok_or(Error::Unknown(command))?;
        if record.basis != basis {
            return Err(other_call());
        }
        Ok(record.args.clone())
    }
}
