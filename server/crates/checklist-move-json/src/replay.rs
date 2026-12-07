//! Ordered source items for reconstructing an inline legacy deletion replay.

use crate::{Result, limits, payload};
use serde_json::Value;

#[derive(Default)]
pub struct ReplayItems {
    bytes: usize,
    pub initial_files: Vec<Value>,
    pub kept_attachments: Vec<Value>,
}

impl ReplayItems {
    pub fn push(&mut self, section: &str, value: &Value) -> Result<()> {
        let items = match section {
            "initial_files" => &mut self.initial_files,
            "kept_attachments" => &mut self.kept_attachments,
            _ => return Ok(()),
        };
        self.bytes += payload(value)?.len();
        if self.bytes > limits::get("logical_payload_bytes") {
            return Err("legacy graph reply needs paged command replay");
        }
        items.push(value.clone());
        Ok(())
    }
}
