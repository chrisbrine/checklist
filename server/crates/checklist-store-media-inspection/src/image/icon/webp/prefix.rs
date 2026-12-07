use super::{Bits, Heap, IconError};
use std::ops::Range;

const ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];
const MAX_DEPTH: usize = 15;
const PRIMARY_DEPTH: usize = 10;
pub(super) const MAX_ALPHABET: usize = 280 + (1 << 11);

/// The preflight can omit the symbol lookup table when it only needs the decoder's allocation.
pub(super) struct Code<const N: usize> {
    values: [u16; N],
    counts: [usize; MAX_DEPTH + 1],
    kind: Kind,
}

enum Kind {
    Single(u16),
    Pair(u16, u16),
    Canonical(usize),
}

impl<const N: usize> Code<N> {
    pub(super) fn read(bits: &mut Bits<'_>, alphabet: usize) -> Result<(Self, Heap), IconError> {
        if bits.take(1)? == 1 {
            return Self::simple(bits, alphabet);
        }
        let mut lengths = [0; MAX_ALPHABET];
        let lengths = &mut lengths[..alphabet];
        let length_table = read_lengths(bits, lengths)?;
        let code = Self::canonical(lengths)?;
        let mut heap = code.tables()?;
        // While constructing the final tree, the lengths and sorted symbols are both u16 vectors.
        // While reading lengths, the temporary code-length tree is live alongside those lengths.
        heap.peak = (heap.peak + alphabet * 4).max(length_table.peak + alphabet * 2);
        Ok((code, heap))
    }

    fn simple(bits: &mut Bits<'_>, alphabet: usize) -> Result<(Self, Heap), IconError> {
        let pair = bits.take(1)? == 1;
        let wide = bits.take(1)? == 1;
        let first = bits.take(if wide { 8 } else { 1 })?;
        let second = if pair { bits.take(8)? } else { 0 };
        if usize::from(first.max(second)) >= alphabet {
            return Err(IconError::Malformed);
        }
        let kind = if pair {
            Kind::Pair(first, second)
        } else {
            Kind::Single(first)
        };
        Ok((
            Self {
                values: [0; N],
                counts: [0; MAX_DEPTH + 1],
                kind,
            },
            Heap::retained(4 * usize::from(pair)),
        ))
    }

    fn canonical(lengths: &[u8]) -> Result<Self, IconError> {
        let mut counts = [0; MAX_DEPTH + 1];
        for &length in lengths {
            counts[usize::from(length)] += 1;
        }
        counts[0] = 0;
        let depth = counts
            .iter()
            .rposition(|&count| count != 0)
            .ok_or(IconError::Malformed)?;
        if counts[depth] == 1 && counts.iter().sum::<usize>() == 1 {
            let value = lengths
                .iter()
                .position(|&length| length != 0)
                .ok_or(IconError::Malformed)?;
            return Ok(Self {
                values: [0; N],
                counts,
                kind: Kind::Single(value as u16),
            });
        }
        let used: usize = counts
            .iter()
            .enumerate()
            .map(|(width, count)| count << (MAX_DEPTH - width))
            .sum();
        if used != 1 << MAX_DEPTH {
            return Err(IconError::Malformed);
        }
        let mut code = Self {
            values: [0; N],
            counts,
            kind: Kind::Canonical(depth),
        };
        if N != 0 {
            code.index_symbols(lengths);
        }
        Ok(code)
    }

    fn index_symbols(&mut self, lengths: &[u8]) {
        let mut offsets = [0; MAX_DEPTH + 1];
        for length in 1..=MAX_DEPTH {
            offsets[length] = offsets[length - 1] + self.counts[length - 1];
        }
        for (symbol, &length) in lengths
            .iter()
            .enumerate()
            .filter(|(_, length)| **length != 0)
        {
            let offset = &mut offsets[usize::from(length)];
            self.values[*offset] = symbol as u16;
            *offset += 1;
        }
    }

    pub(super) fn constant(&self) -> Option<u16> {
        match self.kind {
            Kind::Single(symbol) => Some(symbol),
            _ => None,
        }
    }

    pub(super) fn symbol(&self, bits: &mut Bits<'_>) -> Result<u16, IconError> {
        match self.kind {
            Kind::Single(symbol) => Ok(symbol),
            Kind::Pair(zero, one) => Ok(if bits.take(1)? == 0 { zero } else { one }),
            Kind::Canonical(depth) => canonical_symbol(bits, &self.counts[1..=depth], &self.values),
        }
    }

    fn tables(&self) -> Result<Heap, IconError> {
        let Kind::Canonical(depth) = self.kind else {
            return Ok(Heap::retained(0));
        };
        let primary = 2 << depth.min(PRIMARY_DEPTH);
        let secondary = if depth > PRIMARY_DEPTH {
            secondary(&self.counts, depth)?
        } else {
            Heap::retained(0)
        };
        Ok(secondary.with_live(primary))
    }
}

fn read_lengths(bits: &mut Bits<'_>, lengths: &mut [u8]) -> Result<Heap, IconError> {
    let mut code_lengths = [0; ORDER.len()];
    let symbols = 4 + usize::from(bits.take(4)?);
    for &symbol in &ORDER[..symbols] {
        code_lengths[symbol] = bits.take(3)? as u8;
    }
    let table = Code::<19>::canonical(&code_lengths)?;
    let mut remaining = lengths.len();
    if bits.take(1)? == 1 {
        let width = 2 + 2 * bits.take(3)? as u8;
        remaining = 2 + usize::from(bits.take(width)?);
        if remaining > lengths.len() {
            return Err(IconError::Malformed);
        }
    }
    let mut position = 0;
    let mut last = 8;
    for _ in 0..remaining {
        let (length, repeat) = match table.symbol(bits)? {
            n @ 0..=15 => (n as u8, 1),
            16 => (last, 3 + usize::from(bits.take(2)?)),
            17 => (0, 3 + usize::from(bits.take(3)?)),
            18 => (0, 11 + usize::from(bits.take(7)?)),
            _ => return Err(IconError::Malformed),
        };
        let end = position + repeat;
        lengths
            .get_mut(position..end)
            .ok_or(IconError::Malformed)?
            .fill(length);
        position = end;
        if length != 0 {
            last = length;
        }
        if position == lengths.len() {
            break;
        }
    }
    let mut heap = table.tables()?;
    heap.peak += 4 * ORDER.len();
    Ok(heap)
}

fn canonical_symbol(
    bits: &mut Bits<'_>,
    counts: &[usize],
    symbols: &[u16],
) -> Result<u16, IconError> {
    let (mut offset, mut value) = (0, 0);
    for &count in counts {
        value = 2 * value + usize::from(bits.take(1)?);
        if value < count {
            return Ok(symbols[offset + value]);
        }
        value -= count;
        offset += count;
    }
    Err(IconError::Malformed)
}

const SLOTS_PER_PREFIX: usize = 1 << (MAX_DEPTH - PRIMARY_DEPTH);

// image-webp 0.2.5 lossless/decoder/huffman.rs:87–172. Canonical codewords in the same 10-bit prefix
// share a subtable. Track u16 capacities and transient storage when Vec grows or doubles.
fn secondary(counts: &[usize], depth: usize) -> Result<Heap, IconError> {
    let mut position: usize = (1..=PRIMARY_DEPTH)
        .map(|length| counts[length] << (MAX_DEPTH - length))
        .sum();
    let mut last_prefix = None;
    let mut entries = 0;
    let mut heap = Heap::retained(0);
    for (length, count) in counts
        .iter()
        .enumerate()
        .take(depth + 1)
        .skip(PRIMARY_DEPTH + 1)
    {
        let end = position + (count << (MAX_DEPTH - length));
        let width = 1 << (length - PRIMARY_DEPTH);
        let prefixes = new_prefixes(position..end, last_prefix);
        if !prefixes.is_empty() {
            last_prefix = Some(prefixes.end - 1);
        }
        for _ in prefixes {
            entries += width;
            heap.grow(entries * 2, 8);
        }
        position = end;
        if length < depth && last_prefix == Some(position / SLOTS_PER_PREFIX) {
            entries += width;
            heap.grow(entries * 2, 8);
        }
    }
    if entries > 4096 {
        return Err(IconError::Malformed);
    }
    Ok(heap)
}

fn new_prefixes(symbols: Range<usize>, last_prefix: Option<usize>) -> Range<usize> {
    if symbols.is_empty() {
        return 0..0;
    }
    let first = symbols.start / SLOTS_PER_PREFIX;
    let start = first + usize::from(last_prefix == Some(first));
    start..symbols.end.div_ceil(SLOTS_PER_PREFIX)
}
