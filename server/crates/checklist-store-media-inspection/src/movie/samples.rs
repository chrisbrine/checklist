use super::{be32, read};
use std::ops::Range;

pub(super) struct Samples<'a> {
    pub(super) count: u32,
    fixed_size: u32,
    sizes: &'a [u8],
}

impl<'a> Samples<'a> {
    pub(super) fn parse(bytes: &'a [u8]) -> Option<Self> {
        let fixed_size = be32(bytes, 4)?;
        let count = be32(bytes, 8)?;
        let sizes = bytes.get(12..)?;
        let expected = if fixed_size == 0 {
            (count as usize).checked_mul(4)?
        } else {
            0
        };
        // Bound even default-size audio tables by the source length budget.
        if count == 0 || count > 500 * 1024 * 1024 || sizes.len() != expected {
            return None;
        }
        Some(Self {
            count,
            fixed_size,
            sizes,
        })
    }

    pub(super) fn byte_length(&self, range: Range<u32>) -> Option<u64> {
        if self.fixed_size != 0 {
            return Some(u64::from(self.fixed_size) * u64::from(range.end - range.start));
        }
        self.sizes[(range.start as usize) * 4..(range.end as usize) * 4]
            .chunks_exact(4)
            .try_fold(0u64, |sum, row| {
                let size = be32(row, 0)?;
                (size > 0).then_some(sum + u64::from(size))
            })
    }
}

pub(super) fn timed_samples(bytes: &[u8]) -> Option<u32> {
    table_rows(bytes, 8)?
        .chunks_exact(8)
        .try_fold(0u32, |sum, row| {
            let run = be32(row, 0)?;
            let delta = be32(row, 4)?;
            if run == 0 || delta == 0 {
                return None;
            }
            sum.checked_add(run)
        })
}

pub(super) fn mapped_samples(row: &[u8], descriptions: u32) -> Option<u32> {
    let samples = be32(row, 4)?;
    (1..=descriptions)
        .contains(&be32(row, 8)?)
        .then_some(samples)
}

pub(super) fn chunk_offset(offset: &[u8], width: usize) -> Option<u64> {
    if width == 4 {
        be32(offset, 0).map(u64::from)
    } else {
        read(offset, 0).map(u64::from_be_bytes)
    }
}

pub(super) fn chunk_end(
    start: u64,
    length: u64,
    last_end: u64,
    data: &[Range<u64>],
) -> Option<u64> {
    let end = start.checked_add(length)?;
    let region = data.get(
        data.partition_point(|range| range.start <= start)
            .checked_sub(1)?,
    )?;
    (start >= last_end && end <= region.end).then_some(end)
}

pub(super) fn table_rows(bytes: &[u8], width: usize) -> Option<&[u8]> {
    let rows = bytes.get(8..)?;
    (rows.len() == (be32(bytes, 4)? as usize).checked_mul(width)?).then_some(rows)
}
