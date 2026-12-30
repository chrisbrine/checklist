use super::super::{
    JpegFrame, jpeg_frame, jpeg_options,
    png::{png_chunk, png_chunk_unchecked},
};
use super::{IconError, MAX_BYTES, Orientation, PNG, Raster, Samples, Size, webp};
use crate::{be32, read};
use std::io::Cursor;
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace};
use zune_jpeg::JpegDecoder;

mod jpeg;

const METADATA_MEMORY: usize = 16 * 1024 * 1024;
const MIB: usize = 1024 * 1024;
const DECODE_BUDGET: usize = 48 * MIB;
// The thumbnail encoder runs after the source raster has been dropped.
const THUMBNAIL_MEMORY: usize = MIB;

#[derive(Clone, Copy)]
pub(super) enum IconFormat {
    Png(Size),
    Jpeg(Size),
    Webp(Size),
}

pub(in crate::image) fn check_jpeg_budget(frame: &JpegFrame<'_>) -> Result<usize, IconError> {
    jpeg::check_budget(frame)
}

pub(super) fn inspect(bytes: &[u8]) -> Result<(IconFormat, usize), IconError> {
    if bytes.len() > MAX_BYTES {
        return Err(IconError::TooLarge);
    }
    let (format, decode) = if let Some(chunks) = bytes.strip_prefix(PNG) {
        let size = png_size(chunks)?;
        // png 0.18.1: normalized output, Decoder::set_limits, and unfiltering rows.
        let mem = 4 * size.pixels() + (4 * bytes.len()).min(METADATA_MEMORY + 4 * MIB) + MIB;
        (IconFormat::Png(size), mem)
    } else if bytes.starts_with(b"\xff\xd8") {
        let (size, mem) = jpeg::inspect(bytes)?;
        (IconFormat::Jpeg(size), mem)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        let header = webp_header(bytes)?;
        let size = header.size;
        (
            IconFormat::Webp(size),
            webp_working_bytes(header, bytes.len())?,
        )
    } else {
        return Err(IconError::Unsupported);
    };
    Ok((format, decode.max(THUMBNAIL_MEMORY)))
}

pub(super) fn decode_with(bytes: &[u8], format: IconFormat) -> Result<Raster, IconError> {
    match format {
        IconFormat::Png(size) => png(bytes, size),
        IconFormat::Jpeg(size) => jpeg(bytes, size),
        IconFormat::Webp(size) => webp(bytes, size),
    }
}

fn padded_area(Size(width, height): Size, block: u32) -> usize {
    (width.next_multiple_of(block) * height.next_multiple_of(block)) as usize
}

fn png(bytes: &[u8], size: Size) -> Result<Raster, IconError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: METADATA_MEMORY,
    });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| IconError::Malformed)?;
    let needed = reader.output_buffer_size().ok_or(IconError::Malformed)?;
    if needed > size.pixels() * 4 {
        return Err(IconError::Malformed);
    }
    let mut pixels = vec![0; needed];
    let frame = reader
        .next_frame(&mut pixels)
        .map_err(|_| IconError::Malformed)?;
    reader.finish().map_err(|_| IconError::Malformed)?;
    let samples = match frame.color_type {
        png::ColorType::Grayscale => Samples::Gray,
        png::ColorType::GrayscaleAlpha => Samples::GrayAlpha,
        png::ColorType::Rgb => Samples::Rgb,
        png::ColorType::Rgba => Samples::Rgba,
        png::ColorType::Indexed => return Err(IconError::Malformed),
    };
    if frame.buffer_size() != size.pixels() * samples.channels() {
        return Err(IconError::Malformed);
    }
    Ok(Raster {
        size,
        samples,
        pixels,
        orientation: Orientation::read(reader.info().exif_metadata.as_deref()),
    })
}

fn png_size(mut chunks: &[u8]) -> Result<Size, IconError> {
    let (kind, header) = png_chunk(&mut chunks).ok_or(IconError::Malformed)?;
    if &kind != b"IHDR" {
        return Err(IconError::Malformed);
    }
    let width = be32(header, 0).ok_or(IconError::Malformed)?;
    let height = be32(header, 4).ok_or(IconError::Malformed)?;
    let size = Size(width, height).checked()?;
    // png::Decoder verifies chunk CRCs once during decode; check structural chunk framing,
    // animation rejection, and IHDR/IEND CRCs here without repeating multi-MiB CRC32 passes.
    while let Some((kind, data)) = png_chunk_unchecked(&mut chunks) {
        match &kind {
            b"acTL" | b"fcTL" | b"fdAT" => return Err(IconError::Animated),
            b"IEND" if chunks.is_empty() && data.is_empty() => return Ok(size),
            b"IEND" => break,
            _ => (),
        }
    }
    Err(IconError::Malformed)
}

fn jpeg(bytes: &[u8], size: Size) -> Result<Raster, IconError> {
    let Size(width, height) = size;
    // JPEG has no alpha channel, so the resampler can supply opaque alpha.
    let options = jpeg_options(width, height).jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|_| IconError::Malformed)?;
    let decoded_size = decoder
        .info()
        .map(|info| (u32::from(info.width), u32::from(info.height)));
    if decoded_size != Some((width, height))
        || decoder.output_buffer_size() != Some(size.pixels() * 3)
    {
        return Err(IconError::Malformed);
    }
    let mut pixels = vec![0; size.pixels() * 3];
    decoder
        .decode_into(&mut pixels)
        .map_err(|_| IconError::Malformed)?;
    Ok(Raster {
        size,
        samples: Samples::Rgb,
        pixels,
        orientation: Orientation::read(decoder.exif().map(Vec::as_slice)),
    })
}

fn webp(bytes: &[u8], size: Size) -> Result<Raster, IconError> {
    let mut decoder =
        image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(|_| IconError::Malformed)?;
    decoder.set_memory_limit(METADATA_MEMORY);
    if decoder.is_animated() {
        return Err(IconError::Animated);
    }
    if decoder.dimensions() != (size.0, size.1) {
        return Err(IconError::Malformed);
    }
    let samples = if decoder.has_alpha() {
        Samples::Rgba
    } else {
        Samples::Rgb
    };
    let mut pixels = vec![0; size.pixels() * samples.channels()];
    decoder
        .read_image(&mut pixels)
        .map_err(|_| IconError::Malformed)?;
    let exif = decoder.exif_metadata().map_err(|_| IconError::Malformed)?;
    Ok(Raster {
        size,
        samples,
        pixels,
        orientation: Orientation::read(exif.as_deref()),
    })
}

struct WebpHeader<'a> {
    size: Size,
    lossless: Option<&'a [u8]>,
    has_alpha: bool,
    compressed_alpha: Option<&'a [u8]>,
}

fn webp_working_bytes(header: WebpHeader<'_>, encoded: usize) -> Result<usize, IconError> {
    let pixels = header.size.pixels();
    let output = pixels * (3 + usize::from(header.has_alpha));
    let buffers = if let Some(payload) = header.lossless {
        // image-webp 0.2.5 decoder.rs:681–692. Opaque VP8L keeps the RGB destination
        // and an RGBA temporary live while decoding.
        let conversion = 4 * pixels * usize::from(!header.has_alpha);
        let live = output + conversion;
        live + lossless_scratch(payload, header.size, live)?.peak
    } else {
        vp8_working_bytes(header, encoded, output)?
    };
    // The decoder's chunk map stays live during the EXIF copy as well as during decode.
    Ok(buffers.max(output + encoded) + MIB)
}

fn vp8_working_bytes(
    header: WebpHeader<'_>,
    encoded: usize,
    output: usize,
) -> Result<usize, IconError> {
    let pixels = header.size.pixels();
    let live = output + padded_area(header.size, 16) * 3 / 2;
    let alpha = if let Some(payload) = header.compressed_alpha {
        // extended.rs:284–294. YUV and the output remain live. The green plane is
        // allocated after the tables drop, with the RGBA temporary and transforms still live.
        let scratch = lossless_scratch(payload, header.size, live + 4 * pixels)?;
        4 * pixels + scratch.peak.max(pixels + scratch.transforms)
    } else {
        pixels * usize::from(header.has_alpha)
    };
    // A VP8 partition can allocate from a 24-bit size before the read fails.
    // The final partition can retain both growing input and its aligned copy.
    let partitions = (encoded + 16 * MIB).max(3 * encoded);
    let buffers = live + alpha.max(partitions);
    if buffers + MIB > DECODE_BUDGET {
        return Err(IconError::TooLarge);
    }
    Ok(buffers)
}

fn lossless_scratch(payload: &[u8], size: Size, live: usize) -> Result<webp::Scratch, IconError> {
    let remaining = DECODE_BUDGET
        .checked_sub(live + MIB)
        .ok_or(IconError::TooLarge)?;
    webp::scratch(payload, size, remaining)
}

#[derive(Default)]
struct WebpChunks<'a> { raster: Option<Size>, canvas: Option<Size>, lossless: Option<&'a [u8]>, alpha: Option<&'a [u8]> }

fn apply_webp_raster<'a>(state: &mut WebpChunks<'a>, kind: [u8; 4], data: &'a [u8]) -> Result<(), IconError> {
    if state.raster.is_some() { return Err(IconError::Malformed); }
    state.raster = Some(webp_bitstream_size(kind, data)?);
    if &kind == b"VP8L" { state.lossless = Some(data.get(5..).ok_or(IconError::Malformed)?); }
    Ok(())
}

fn apply_webp_chunk<'a>(state: &mut WebpChunks<'a>, kind: [u8; 4], data: &'a [u8]) -> Result<(), IconError> {
    match &kind {
        b"ANIM" | b"ANMF" => return Err(IconError::Animated),
        b"VP8X" if data.len() == 10 && state.canvas.is_none() => state.canvas = Some(webp_canvas_size(data)?),
        b"VP8 " | b"VP8L" => apply_webp_raster(state, kind, data)?,
        b"ALPH" if state.alpha.is_none() => state.alpha = Some(data),
        b"VP8X" => return Err(IconError::Malformed),
        _ => (),
    }
    Ok(())
}

fn scan_webp_chunks<'a>(mut chunks: &'a [u8]) -> Result<WebpChunks<'a>, IconError> {
    let mut state = WebpChunks::default();
    while !chunks.is_empty() {
        let (kind, data) = webp_chunk(&mut chunks)?;
        apply_webp_chunk(&mut state, kind, data)?;
    }
    Ok(state)
}

fn webp_header(bytes: &[u8]) -> Result<WebpHeader<'_>, IconError> {
    let declared = u32::from_le_bytes(read(bytes, 4).ok_or(IconError::Malformed)?) as usize;
    if bytes.len().checked_sub(8) != Some(declared) { return Err(IconError::Malformed); }
    let state = scan_webp_chunks(bytes.get(12..).ok_or(IconError::Malformed)?)?;
    if state.canvas.is_some() && state.canvas != state.raster { return Err(IconError::Malformed); }
    let has_alpha = webp_has_alpha(bytes);
    let compressed_alpha = state.alpha.and_then(|d| d.split_first().filter(|(f, _)| has_alpha && *f & 3 == 1).map(|(_, p)| p));
    Ok(WebpHeader { size: state.raster.ok_or(IconError::Malformed)?, lossless: state.lossless, has_alpha, compressed_alpha })
}

fn webp_has_alpha(bytes: &[u8]) -> bool {
    // The pinned decoder uses the first chunk to choose the alpha flag. The
    // VP8L bitstream flag is the high nibble of its fifth payload byte.
    let flag = match bytes.get(12..16) {
        Some(b"VP8X") => bytes.get(20),
        Some(b"VP8L") => bytes.get(24),
        _ => None,
    };
    flag.is_some_and(|flag| flag & 0x10 != 0)
}

fn webp_canvas_size(data: &[u8]) -> Result<Size, IconError> {
    if data[0] & 2 != 0 {
        return Err(IconError::Animated);
    }
    let edge = |i| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], 0]) + 1;
    Size(edge(4), edge(7)).checked()
}

fn webp_chunk<'a>(chunks: &mut &'a [u8]) -> Result<([u8; 4], &'a [u8]), IconError> {
    let kind = read::<4>(chunks, 0).ok_or(IconError::Malformed)?;
    let len = u32::from_le_bytes(read(chunks, 4).ok_or(IconError::Malformed)?) as usize;
    let (data, rest) = chunks
        .get(8..)
        .and_then(|body| body.split_at_checked(len))
        .ok_or(IconError::Malformed)?;
    *chunks = if len.is_multiple_of(2) {
        rest
    } else {
        rest.strip_prefix(&[0]).ok_or(IconError::Malformed)?
    };
    Ok((kind, data))
}

fn webp_bitstream_size(kind: [u8; 4], data: &[u8]) -> Result<Size, IconError> {
    if &kind == b"VP8L" {
        let header = u32::from_le_bytes(read(data, 1).ok_or(IconError::Malformed)?);
        if data[0] != 0x2f || header >> 29 != 0 {
            return Err(IconError::Malformed);
        }
        return Size((header & 0x3fff) + 1, ((header >> 14) & 0x3fff) + 1).checked();
    }
    let width = u16::from_le_bytes(read(data, 6).ok_or(IconError::Malformed)?) & 0x3fff;
    let height = u16::from_le_bytes(read(data, 8).ok_or(IconError::Malformed)?) & 0x3fff;
    Size(width.into(), height.into()).checked()
}
