//! Channel-local staged attachment and icon receipts for exact replay.

use super::{CaptureFailure, refusal};
use crate::commands::{Digest, Error};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

const RECEIPTS: usize = 64;

#[derive(Clone, Default)]
pub(crate) struct StageReceipts(Arc<Mutex<VecDeque<StageReceipt>>>);

struct StageReceipt {
    command: Uuid,
    basis: Digest,
    args: Value,
}

impl StageReceipts {
    pub(in crate::commands::mcp::channel) fn is_empty(&self) -> bool {
        self.0.lock().is_ok_and(|queue| queue.is_empty())
    }

    pub(super) fn remember(&self, command: Option<Uuid>, basis: Digest, mut args: Value) {
        let Some(command) = command else {
            return;
        };
        args.as_object_mut()
            .expect("normalized asset arguments")
            .remove("command_id");
        let mut queue = self.0.lock().expect("local command stage lock");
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
        });
    }

    pub(super) fn restore(&self, command: Uuid, basis: Digest) -> Result<Value, CaptureFailure> {
        let queue = self.0.lock().expect("local command stage lock");
        let record = queue
            .iter()
            .find(|stage| stage.command == command)
            .ok_or(Error::Unknown(command))?;
        if record.basis != basis {
            return Err(refusal("INVALID_INPUT"));
        }
        Ok(record.args.clone())
    }
}
