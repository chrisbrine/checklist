use super::lease::{self, Lease};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

const BASE_DOWNLOAD_BUDGET: Duration = Duration::from_secs(60);
const BYTES_PER_EXTRA_SECOND: u64 = 1024 * 1024;

pub(super) fn replay_range(lease: &Lease, whole: bool) -> (u64, u64) {
    if whole { (0, lease::RANGE_BYTES) } else { (lease.offset, lease.length) }
}

pub(super) fn project_content(data: &mut Value, whole: bool, lease: &Lease, length: u64, content: Value) {
    let fields = data.as_object_mut().expect("validated lease object");
    for key in ["transfer", "read_hold_id", "read_hold_expires_at", "chunk_sha256"] {
        fields.remove(key);
    }
    let offset = if whole { 0 } else { lease.offset };
    data["offset"] = json!(offset);
    data["length"] = json!(length);
    data["next_offset"] = json!(offset + length);
    data["eof"] = json!(offset + length == lease.size);
    data["content"] = content;
}

pub(super) fn direct_chunk(whole: bool, first: &Lease, anchor: &Lease) -> Option<Digest> {
    if whole || anchor.offset != first.offset || anchor.length != first.length {
        return None;
    }
    anchor.chunk_sha256
}

pub(super) fn size_matched_deadline(length: u64, outer: Instant) -> Instant {
    let extra = Duration::from_secs(length / BYTES_PER_EXTRA_SECOND);
    outer.min(Instant::now() + BASE_DOWNLOAD_BUDGET + extra)
}

/// Only a successful reply that carries no error holds a lease. The server can
/// report an unavailable receipt projection with a succeeded command outcome;
/// that refusal reaches the caller unchanged, with its command ID and details.
pub(super) fn is_lease_reply(reply: &Value) -> bool {
    let result = &reply["result"];
    let envelope = &result["structuredContent"];
    envelope["command_outcome"] == "succeeded"
        && envelope.get("error").is_none()
        && result["isError"] != true
}
