//! Byte range checks for read leases.

use super::{Lease, selection};
use crate::{
    backend::ReadRange,
    versions::{Error, MAX_RANGE_BYTES},
};

/// Why a lease whose range no longer matches its object gets no transfer.
pub(super) fn unleased_reason(lease: &Lease) -> &'static str {
    if lease.length == 0 {
        "empty_range"
    } else {
        "range_changed"
    }
}

pub(super) fn leased_bytes(
    owner: bool,
    range: Option<ReadRange>,
    object: &selection::Object,
    lease: &Lease,
) -> Option<u64> {
    let bytes = range.map_or(object.size, |r| r.end() - r.start() + 1);
    let ok = (bytes > 0 || owner)
        && lease.length == bytes
        && lease.offset == range.map_or(0, ReadRange::start)
        && lease.sha256 == object.digest;
    ok.then_some(bytes)
}

pub(super) fn range(
    owner_limit: Option<u64>,
    size: u64,
    requested: Option<(u64, u64)>,
) -> Result<(u64, u64, Option<ReadRange>), Error> {
    let Some((offset, length)) = requested else {
        let limit = owner_limit.unwrap_or(MAX_RANGE_BYTES);
        if size > limit {
            return Err(Error::TooLarge { size, limit });
        }
        let range = if owner_limit.is_some() || size == 0 {
            None
        } else {
            Some(ReadRange::new(0, size - 1)?)
        };
        return Ok((0, size, range));
    };
    if !(1..=MAX_RANGE_BYTES).contains(&length) || (offset >= size && (offset != 0 || size != 0)) {
        return Err(Error::InvalidInput);
    }
    let length = length.min(size - offset);
    let range = if length == 0 {
        None
    } else {
        Some(ReadRange::new(offset, offset + length - 1)?)
    };
    Ok((offset, length, range))
}
