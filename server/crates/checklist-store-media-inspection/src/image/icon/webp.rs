//! Allocation preflight for the control streams of image-webp 0.2.5.
//! This reads the transform and entropy-map symbols without allocating their rasters.
//! The main image's pixel data is left entirely to the decoder.

mod prefix;

use super::{IconError, Size};
use prefix::{Code, MAX_ALPHABET};

const ALPHABETS: [usize; 5] = [280, 256, 256, 256, 40];
// Five enums containing two Vecs and a u16, with room for padding and a discriminant.
const GROUP_BYTES: usize = 5 * (2 * size_of::<Vec<u16>>() + align_of::<Vec<u16>>());

pub(super) struct Scratch {
    pub(super) peak: usize,
    pub(super) transforms: usize,
}

pub(super) fn scratch(payload: &[u8], size: Size, remaining: usize) -> Result<Scratch, IconError> {
    let mut bits = Bits::new(payload);
    let mut width = size.0 as usize;
    let height = size.1 as usize;
    let mut seen = 0;
    let mut transforms = 0;
    let mut peak = 0;
    // image-webp 0.2.5 lossless/decoder/mod.rs:176–260. The transforms stay live
    // through decoding and can reduce the width used by later control images.
    while bits.take(1)? == 1 {
        let kind = bits.take(2)?;
        if seen & (1 << kind) != 0 {
            return Err(IconError::Malformed);
        }
        seen |= 1 << kind;
        let pixels = transform_pixels(&mut bits, kind, &mut width, height)?;
        if pixels != 0 {
            transforms += 4 * pixels;
            let (_, group) = read_control_image(&mut bits, pixels)?;
            peak = peak.max(transforms + group);
        }
    }
    let cache = read_cache(&mut bits)?;
    let (groups, map) = read_entropy_map(&mut bits, width, height)?;
    let live = transforms + 4 * cache;
    let table_limit = remaining.saturating_sub(live.saturating_add(map.live));
    let tables = read_groups(&mut bits, cache, groups, table_limit)?;
    peak = peak.max(live.saturating_add(map.peak.max(map.live.saturating_add(tables))));
    if peak > remaining {
        return Err(IconError::TooLarge);
    }
    Ok(Scratch { peak, transforms })
}

fn transform_pixels(
    bits: &mut Bits<'_>,
    kind: u16,
    width: &mut usize,
    height: usize,
) -> Result<usize, IconError> {
    match kind {
        0 | 1 => {
            let tile = 4 << bits.take(3)?;
            Ok(width.div_ceil(tile) * height.div_ceil(tile))
        }
        2 => Ok(0),
        _ => {
            let colors = usize::from(bits.take(8)?) + 1;
            let packing = match colors {
                1..=2 => 8,
                3..=4 => 4,
                5..=16 => 2,
                _ => 1,
            };
            *width = width.div_ceil(packing);
            Ok(colors)
        }
    }
}

fn read_cache(bits: &mut Bits<'_>) -> Result<usize, IconError> {
    if bits.take(1)? == 0 {
        return Ok(0);
    }
    match bits.take(4)? {
        n @ 1..=11 => Ok(1 << n),
        _ => Err(IconError::Malformed),
    }
}

fn read_entropy_map(
    bits: &mut Bits<'_>,
    width: usize,
    height: usize,
) -> Result<(usize, Heap), IconError> {
    if bits.take(1)? == 0 {
        return Ok((1, Heap::retained(0)));
    }
    let tile = 4 << bits.take(3)?;
    let pixels = width.div_ceil(tile) * height.div_ceil(tile);
    let (largest_group, control_peak) = read_control_image(bits, pixels)?;
    // image-webp 0.2.5 lossless/decoder/mod.rs:286–305. The RGBA map is decoded,
    // then collected into u16 IDs while that raster is still live.
    let map = Heap {
        live: 2 * pixels,
        peak: 4 * pixels + control_peak.max(2 * pixels),
    };
    Ok((usize::from(largest_group) + 1, map))
}

fn read_control_image(bits: &mut Bits<'_>, pixels: usize) -> Result<(u16, usize), IconError> {
    let cache = read_cache(bits)?;
    let ([green, red, blue, alpha, distance], trees) = read_control_group(bits, cache)?;
    let peak = trees.peak.max(trees.live + 4 * GROUP_BYTES) + 4 * cache;
    let largest = if let [Some(g @ 0..=255), Some(r), Some(_), Some(_)] = [
        green.constant(),
        red.constant(),
        blue.constant(),
        alpha.constant(),
    ] {
        (r << 8) | g
    } else {
        scan_control_pixels(bits, pixels, [&green, &red, &blue, &alpha, &distance])?
    };
    Ok((largest, peak))
}

// Only a literal can introduce a new map ID. A back-reference or cache hit repeats a
// previous value or zero. Counting pixels and reading literals is enough to find the max.
fn scan_control_pixels(
    bits: &mut Bits<'_>,
    pixels: usize,
    [green, red, blue, alpha, distance]: [&Code<MAX_ALPHABET>; 5],
) -> Result<u16, IconError> {
    let mut largest = 0;
    let mut used = 0;
    while used < pixels {
        match green.symbol(bits)? {
            g @ 0..=255 => {
                largest = largest.max((red.symbol(bits)? << 8) | g);
                blue.symbol(bits)?;
                alpha.symbol(bits)?;
                used += 1;
            }
            n @ 256..=279 => {
                used += copy_value(bits, n - 256)?;
                let prefix = distance.symbol(bits)?;
                copy_value(bits, prefix)?;
            }
            _ => used += 1,
        }
    }
    (used == pixels)
        .then_some(largest)
        .ok_or(IconError::Malformed)
}

fn copy_value(bits: &mut Bits<'_>, prefix: u16) -> Result<usize, IconError> {
    if prefix < 4 {
        return Ok(usize::from(prefix) + 1);
    }
    let extra = ((prefix - 2) / 2) as u8;
    let raw = bits.take_value(extra)?;
    Ok(((2 + (usize::from(prefix) & 1)) << extra) + raw + 1)
}

type ControlCodes = [Code<MAX_ALPHABET>; 5];

fn read_control_group(
    bits: &mut Bits<'_>,
    cache: usize,
) -> Result<(ControlCodes, Heap), IconError> {
    let mut heap = Heap::retained(0);
    let mut read = |alphabet| {
        let (code, tree) = Code::read(bits, alphabet)?;
        heap.append(tree);
        Ok(code)
    };
    let [green, red, blue, alpha, distance] = ALPHABETS;
    let codes = [
        read(green + cache)?,
        read(red)?,
        read(blue)?,
        read(alpha)?,
        read(distance)?,
    ];
    Ok((codes, heap))
}

fn read_groups(
    bits: &mut Bits<'_>,
    cache: usize,
    groups: usize,
    limit: usize,
) -> Result<usize, IconError> {
    let mut tables = Heap::retained(0);
    let mut entries = Heap::retained(0);
    let mut peak = 0;
    if GROUP_BYTES * groups.next_power_of_two().max(4) > limit {
        return Err(IconError::TooLarge);
    }
    let mut alphabets = ALPHABETS;
    alphabets[0] += cache;
    for index in 0..groups {
        let mut group = Heap::retained(0);
        for alphabet in alphabets {
            let (_, code) = Code::<0>::read(bits, alphabet)?;
            group.append(code);
        }
        tables.append(group);
        peak = peak.max(entries.live.saturating_add(tables.peak));
        entries.grow((index + 1) * GROUP_BYTES, 4 * GROUP_BYTES);
        peak = peak.max(entries.peak.saturating_add(tables.live));
        // Reallocation only overlaps the tables seen so far, not the next group's tables.
        entries.peak = entries.live;
        tables.peak = tables.live;
        if peak > limit {
            return Err(IconError::TooLarge);
        }
    }
    Ok(peak)
}

#[derive(Clone, Copy)]
struct Heap {
    live: usize,
    peak: usize,
}

impl Heap {
    fn retained(bytes: usize) -> Self {
        Self {
            live: bytes,
            peak: bytes,
        }
    }

    fn with_live(self, live: usize) -> Self {
        Self {
            live: self.live.saturating_add(live),
            peak: self.peak.saturating_add(live),
        }
    }

    fn append(&mut self, allocation: Self) {
        self.peak = self.peak.max(self.live.saturating_add(allocation.peak));
        self.live = self.live.saturating_add(allocation.live);
    }

    fn grow(&mut self, required: usize, minimum: usize) {
        if required > self.live {
            let capacity = required.max(self.live.saturating_mul(2)).max(minimum);
            self.peak = self.peak.max(self.live.saturating_add(capacity));
            self.live = capacity;
        }
    }
}

struct Bits<'a> {
    bytes: &'a [u8],
    pending: u32,
    available: u8,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pending: 0,
            available: 0,
        }
    }

    fn take(&mut self, width: u8) -> Result<u16, IconError> {
        Ok(self.take_value(width)? as u16)
    }

    fn take_value(&mut self, width: u8) -> Result<usize, IconError> {
        while self.available < width {
            let (&byte, rest) = self.bytes.split_first().ok_or(IconError::Malformed)?;
            self.bytes = rest;
            self.pending |= u32::from(byte) << self.available;
            self.available += 8;
        }
        let value = self.pending & ((1 << width) - 1);
        self.pending >>= width;
        self.available -= width;
        Ok(value as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::{IconError, Size, scratch};

    #[test]
    fn webp_scratch_refuses_a_charge_that_exceeds_the_remaining_budget() {
        let webp = include_bytes!("../../../fixtures/icon-lossless-2048-rgb.webp");
        let size = Size(2048, 2048);
        assert_eq!(&webp[12..16], b"VP8L");
        let payload = &webp[25..];
        let required = scratch(payload, size, usize::MAX).unwrap().peak;
        assert_eq!(scratch(payload, size, required).unwrap().peak, required);
        assert_eq!(
            scratch(payload, size, required - 1).err(),
            Some(IconError::TooLarge)
        );
    }
}
