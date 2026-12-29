use super::IMAGE_PIXELS;
use crate::{be32, read};

mod inflate;
use inflate::{PngInflater, PngScanlines};

pub(super) fn validate_png(mut chunks: &[u8]) -> Option<()> {
    let (kind, header) = png_chunk(&mut chunks)?;
    if &kind != b"IHDR" || header.len() != 13 {
        return None;
    }
    let (width, height) = (be32(header, 0)?, be32(header, 4)?);
    if !(1..=IMAGE_PIXELS).contains(&width.checked_mul(height)?) {
        return None;
    }
    let (depth, color, interlace) = (header[8], header[9], header[12]);
    let channels = match (color, depth) {
        (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) => 1,
        (2, 8 | 16) => 3,
        (4, 8 | 16) => 2,
        (6, 8 | 16) => 4,
        _ => return None,
    };
    if header[10] != 0 || header[11] != 0 || interlace > 1 {
        return None;
    }
    let scanlines = PngScanlines::new(
        width as usize,
        height as usize,
        usize::from(depth) * channels,
        interlace == 1,
    );
    stream_png_chunks(chunks, color, depth, scanlines)
}

struct ChunkState {
    color: u8,
    depth: u8,
    palette: usize,
    transparency: bool,
    started_idat: bool,
    ended_idat: bool,
    inflater: PngInflater,
}

impl ChunkState {
    fn step(&mut self, kind: &[u8; 4], data: &[u8], at_end: bool) -> Option<bool> {
        self.ended_idat |= self.started_idat && kind != b"IDAT";
        match kind {
            b"PLTE" => self.on_plte(data)?,
            b"tRNS" => self.on_trns(data)?,
            b"IDAT" => self.on_idat(data)?,
            b"IEND" => return self.on_iend(data, at_end),
            _ if kind[0].is_ascii_lowercase() => (),
            _ => return None,
        }
        Some(false)
    }

    fn on_plte(&mut self, data: &[u8]) -> Option<()> {
        if self.started_idat || self.transparency || self.palette != 0 {
            return None;
        }
        self.palette = palette_size(data, self.color, self.depth)?;
        Some(())
    }

    fn on_trns(&mut self, data: &[u8]) -> Option<()> {
        if self.started_idat || self.transparency {
            return None;
        }
        validate_transparency(data.len(), self.color, self.palette)?;
        self.transparency = true;
        Some(())
    }

    fn on_idat(&mut self, data: &[u8]) -> Option<()> {
        if self.ended_idat || (self.color == 3 && self.palette == 0) {
            return None;
        }
        self.started_idat = true;
        self.inflater.feed(data, true)
    }

    fn on_iend(&self, data: &[u8], at_end: bool) -> Option<bool> {
        (self.started_idat && data.is_empty() && at_end).then_some(true)
    }
}

fn stream_png_chunks(
    mut chunks: &[u8],
    color: u8,
    depth: u8,
    scanlines: PngScanlines,
) -> Option<()> {
    let mut state = ChunkState {
        color,
        depth,
        palette: 0,
        transparency: false,
        started_idat: false,
        ended_idat: false,
        inflater: PngInflater::new(scanlines),
    };
    for _ in 1..4096 {
        let (kind, data) = png_chunk(&mut chunks)?;
        if state.step(&kind, data, chunks.is_empty())? {
            return state.inflater.finish();
        }
    }
    None
}

fn palette_size(data: &[u8], color: u8, depth: u8) -> Option<usize> {
    let entries = data.len() / 3;
    let max_entries = match color {
        2 | 6 => 256,
        3 => 1 << depth,
        _ => return None,
    };
    (data.len().is_multiple_of(3) && (1..=max_entries).contains(&entries)).then_some(entries)
}

fn validate_transparency(length: usize, color: u8, palette: usize) -> Option<()> {
    let valid = match color {
        0 => length == 2,
        2 => length == 6,
        3 => (1..=palette).contains(&length),
        _ => false,
    };
    valid.then_some(())
}

pub(super) fn png_chunk<'a>(chunks: &mut &'a [u8]) -> Option<([u8; 4], &'a [u8])> {
    let raw = parse_chunk(chunks)?;
    if crc32fast::hash(raw.body) != raw.crc {
        return None;
    }
    Some((raw.kind, raw.data))
}

pub(super) fn png_chunk_unchecked<'a>(chunks: &mut &'a [u8]) -> Option<([u8; 4], &'a [u8])> {
    let raw = parse_chunk(chunks)?;
    if matches!(&raw.kind, b"IHDR" | b"IEND") && crc32fast::hash(raw.body) != raw.crc {
        return None;
    }
    Some((raw.kind, raw.data))
}

struct RawChunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    crc: u32,
    body: &'a [u8],
}

fn parse_chunk<'a>(chunks: &mut &'a [u8]) -> Option<RawChunk<'a>> {
    let length = be32(chunks, 0)? as usize;
    let (chunk, remaining) = chunks.split_at_checked(length.checked_add(12)?)?;
    let end = chunk.len() - 4;
    let kind = read::<4>(chunk, 4)?;
    if !kind.iter().all(u8::is_ascii_alphabetic) || !kind[2].is_ascii_uppercase() {
        return None;
    }
    let crc = be32(chunk, end)?;
    *chunks = remaining;
    Some(RawChunk {
        kind,
        data: &chunk[8..end],
        crc,
        body: &chunk[4..end],
    })
}
