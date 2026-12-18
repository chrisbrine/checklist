//! Match the kernel's connected endpoint to a single observed descriptor holder.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::ChannelOwner;

use checklist_cli_native_proof::descriptor_holders::{HolderRule, verify_holders};
use std::{io, path::Path, time::Duration};

const INVENTORY_BUDGET: Duration = Duration::from_millis(750);

pub(crate) async fn verify_around_exchange<T>(
    verify: impl Fn() -> io::Result<()>,
    exchange: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    verify()?;
    let reply = exchange.await?;
    verify()?;
    Ok(reply)
}

pub(super) fn stage_verified_file<T>(
    verify: impl FnOnce() -> io::Result<()>,
    stage: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    verify()?;
    stage()
}

fn unavailable() -> io::Error {
    io::Error::other("Linux broker endpoint ownership unavailable")
}

fn verify_inventory(proc: &Path, expected: i32, inode: u32) -> io::Result<()> {
    let link = format!("socket:[{inode}]");
    let rule = HolderRule {
        link: &link,
        allowed: &[expected],
        required: expected,
    };
    verify_holders(proc, &rule, INVENTORY_BUDGET).map_err(|_| unavailable())
}

#[cfg(test)]
#[path = "holder_tests.rs"]
mod tests;
