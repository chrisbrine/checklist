use super::IMAGE_PIXELS;
use crate::{be32, read};
use zune_png as miniz_oxide;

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
    let idat = png_image_data(chunks, color, depth)?;
    validate_png_rows(
        &idat,
        width as usize,
        height as usize,
        usize::from(depth) * channels,
        interlace == 1,
    )
}

fn png_image_data(mut chunks: &[u8], color: u8, depth: u8) -> Option<Vec<u8>> {
    let mut palette = 0;
    let mut transparency = false;
    let mut started_idat = false;
    let mut ended_idat = false;
    let mut idat = Vec::new();
    for _ in 1..4096 {
        let (kind, data) = png_chunk(&mut chunks)?;
        ended_idat |= started_idat && &kind != b"IDAT";
        match &kind {
            b"PLTE" if !started_idat && !transparency && palette == 0 => {
                palette = palette_size(data, color, depth)?;
            }
            b"tRNS" if !started_idat && !transparency => {
                validate_transparency(data.len(), color, palette)?;
                transparency = true;
            }
            b"IDAT" if !ended_idat && (color != 3 || palette != 0) => {
                started_idat = true;
                idat.extend_from_slice(data);
            }
            b"IEND" if started_idat && data.is_empty() && chunks.is_empty() => return Some(idat),
            b"tRNS" => return None,
            _ if kind[0].is_ascii_lowercase() => (),
            _ => return None,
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
    let length = be32(chunks, 0)? as usize;
    let (chunk, remaining) = chunks.split_at_checked(length.checked_add(12)?)?;
    let end = chunk.len() - 4;
    let kind = read::<4>(chunk, 4)?;
    if !kind.iter().all(u8::is_ascii_alphabetic)
        || !kind[2].is_ascii_uppercase()
        || crc32fast::hash(&chunk[4..end]) != be32(chunk, end)?
    {
        return None;
    }
    *chunks = remaining;
    Some((kind, &chunk[8..end]))
}

fn validate_png_rows(
    idat: &[u8],
    width: usize,
    height: usize,
    bits_per_pixel: usize,
    interlaced: bool,
) -> Option<()> {
    use miniz_oxide::inflate::{
        TINFLStatus,
        core::{
            DecompressorOxide, decompress,
            inflate_flags::{
                TINFL_FLAG_PARSE_ZLIB_HEADER, TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
            },
        },
    };

    // Each pass lists its starting column and row, then its column and row strides.
    const ADAM7: [(usize, usize, usize, usize); 7] = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let passes: &[_] = if interlaced { &ADAM7 } else { &[(0, 0, 1, 1)] };
    let scanlines = passes.iter().filter_map(|&(x, y, dx, dy)| {
        let columns = width.saturating_sub(x).div_ceil(dx);
        let rows = height.saturating_sub(y).div_ceil(dy);
        (columns != 0 && rows != 0).then(|| ((columns * bits_per_pixel).div_ceil(8) + 1, rows))
    });
    // The pixel cap bounds each pass. Each pixel accounts for at most eight sample bytes
    // and one filter byte, so the sum fits even on 32-bit targets.
    let expected = scanlines.clone().map(|(stride, rows)| stride * rows).sum();
    let mut raw = vec![0; expected];
    let (status, _, written) = decompress(
        &mut DecompressorOxide::new(),
        idat,
        &mut raw,
        0,
        TINFL_FLAG_PARSE_ZLIB_HEADER | TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
    );
    if status != TINFLStatus::Done || written != expected {
        return None;
    }
    let mut rest = raw.as_slice();
    for (stride, rows) in scanlines {
        let (pass, remaining) = rest.split_at(stride * rows);
        if !pass.chunks_exact(stride).all(|row| row[0] <= 4) {
            return None;
        }
        rest = remaining;
    }
    Some(())
}
