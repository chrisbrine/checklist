//! Convert retained archive descriptors into exact, bounded staging counts.

use crate::{
    Result,
    frame::{integer, postgres_text},
};
use serde_json::Value;

pub struct ArchiveTotals {
    pub selected: i64,
    pub retained: i64,
    pub cleared: i64,
    pub items: i64,
    pub processed: i64,
}

pub fn archive_totals(items: &Value) -> Result<ArchiveTotals> {
    let items = items.as_array().ok_or("archive cleanup originals")?;
    let mut totals = ArchiveTotals {
        selected: 0,
        retained: 0,
        cleared: 0,
        items: items.len() as i64,
        processed: 0,
    };
    for item in items {
        let size = descriptor_size(item)?.ok_or("archive cleanup original size")?;
        add_bytes(&mut totals.selected, size)?;
        match postgres_text(&item["state"])? {
            "removed" => {
                add_bytes(&mut totals.cleared, size)?;
                totals.processed += 1;
            }
            "held" | "suspended" => add_bytes(&mut totals.retained, size)?,
            "canceled" | "already_missing" => totals.processed += 1,
            _ => {}
        }
    }
    Ok(totals)
}

fn add_bytes(total: &mut i64, size: i64) -> Result<()> {
    *total = total
        .checked_add(size)
        .ok_or("archive cleanup bytes overflow")?;
    Ok(())
}

pub fn descriptor_size(data: &Value) -> Result<Option<i64>> {
    ["size", "logical_bytes"]
        .iter()
        .find_map(|key| data.get(key).filter(|v| !v.is_null()))
        .map(integer)
        .transpose()
}
