//! Space charges for a sealed move bundle, including staging and replay overhead.

use super::{
    Result,
    inventory::{Blob, Inventory, Managed},
    limits,
};

/// Map overflow to the same receiver error as an exhausted byte budget.
pub const OVERFLOW: &str = "move staging charge overflow";

pub const NAMESPACE_BYTES: i64 = 64 * 1024;

impl Inventory<'_> {
    pub fn first_pass_charge(&self, manifest_bytes: i64, managed: &ManagedCharge) -> Result<i64> {
        let start = add(
            add(manifest_bytes, NAMESPACE_BYTES)?,
            self.projection_charge(managed)?,
        )?;
        let staged = self
            .files
            .values()
            .try_fold(start, |total, blob| add(total, staged_charge(blob)?))?;
        add(staged, managed.objects)
    }

    pub fn projection_charge(&self, managed: &ManagedCharge) -> Result<i64> {
        let mut charge = cost(0, 1, managed.rows, 4096)?;
        for blob in self
            .files
            .values()
            .filter(|blob| !blob.path.starts_with("managed/"))
        {
            charge = add(charge, cost(blob.bytes()?, 8, blob.record_count, 4096)?)?;
        }
        Ok(charge)
    }
}

#[derive(Default)]
pub struct ManagedCharge {
    rows: i64,
    objects: i64,
}

impl ManagedCharge {
    pub(super) fn add(&mut self, entry: &Managed) -> Result<()> {
        self.rows = add(self.rows, 1)?;
        if entry.state == "captured" && !entry.staging_only() {
            let bytes =
                super::frame::decimal(entry.bytes.as_deref().ok_or("managed object size")?)?;
            self.objects = add(self.objects, object_charge(bytes)?)?;
        }
        Ok(())
    }
}

fn staged_charge(blob: &Blob) -> Result<i64> {
    if blob.path.starts_with("managed/") {
        object_charge(blob.bytes()?)
    } else {
        stream_charge(blob)
    }
}

pub fn stream_charge(blob: &Blob) -> Result<i64> {
    cost(blob.bytes()?, 4, blob.record_count, 1024)
}

pub fn object_charge(bytes: i64) -> Result<i64> {
    cost(
        bytes,
        1,
        bytes / limits::get("multipart_part_bytes") as i64 + 1,
        4096,
    )
}

// Reserve for rows, indexes, spill and WAL as well as logical payloads. Retain
// every attempted write's charge, including aborted COPY or multipart writes.
fn cost(bytes: i64, copies: i64, count: i64, per_item: i64) -> Result<i64> {
    let payload = bytes.checked_mul(copies).ok_or(OVERFLOW)?;
    let overhead = count.checked_mul(per_item).ok_or(OVERFLOW)?;
    add(add(payload, overhead)?, 64 * 1024)
}

fn add(left: i64, right: i64) -> Result<i64> {
    left.checked_add(right).ok_or(OVERFLOW)
}
