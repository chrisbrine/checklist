use super::super::{jpeg as jpeg_dimensions, jpeg_options, png::png_chunk};
use super::{IconError, Orientation, Raster, Samples, Size};
use crate::{be32, read};
use std::io::Cursor;
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace};
use zune_jpeg::JpegDecoder;

const METADATA_MEMORY: usize = 16 * 1024 * 1024;

pub(super) fn png(bytes: &[u8], chunks: &[u8]) -> Result<Raster, IconError> {
    let size = png_size(chunks)?;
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
    while let Some((kind, data)) = png_chunk(&mut chunks) {
        match &kind {
            b"acTL" | b"fcTL" | b"fdAT" => return Err(IconError::Animated),
            b"IEND" if chunks.is_empty() && data.is_empty() => return Ok(size),
            b"IEND" => break,
            _ => (),
        }
    }
    Err(IconError::Malformed)
}

pub(super) fn jpeg(bytes: &[u8]) -> Result<Raster, IconError> {
    let (width, height) = jpeg_dimensions(bytes).ok_or(IconError::Malformed)?;
    let size = Size(width, height).checked()?;
    let options = jpeg_options(width, height).jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|_| IconError::Malformed)?;
    let info = decoder.info().ok_or(IconError::Malformed)?;
    if (u32::from(info.width), u32::from(info.height)) != (width, height)
        || decoder.output_buffer_size() != Some(size.pixels() * 4)
    {
        return Err(IconError::Malformed);
    }
    let mut pixels = vec![0; size.pixels() * 4];
    decoder
        .decode_into(&mut pixels)
        .map_err(|_| IconError::Malformed)?;
    Ok(Raster {
        size,
        samples: Samples::Rgba,
        pixels,
        orientation: Orientation::read(decoder.exif().map(Vec::as_slice)),
    })
}

pub(super) fn webp(bytes: &[u8]) -> Result<Raster, IconError> {
    let size = webp_size(bytes)?;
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

fn webp_size(bytes: &[u8]) -> Result<Size, IconError> {
    let declared = u32::from_le_bytes(read(bytes, 4).ok_or(IconError::Malformed)?) as usize;
    if bytes.len().checked_sub(8) != Some(declared) {
        return Err(IconError::Malformed);
    }
    let mut chunks = bytes.get(12..).ok_or(IconError::Malformed)?;
    let (mut raster, mut canvas) = (None, None);
    while !chunks.is_empty() {
        let (kind, data) = webp_chunk(&mut chunks)?;
        match &kind {
            b"ANIM" | b"ANMF" => return Err(IconError::Animated),
            b"VP8X" if data.len() == 10 && canvas.is_none() => {
                if data[0] & 2 != 0 {
                    return Err(IconError::Animated);
                }
                let edge = |i| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], 0]) + 1;
                canvas = Some(Size(edge(4), edge(7)).checked()?);
            }
            b"VP8 " | b"VP8L" if raster.is_none() => {
                raster = Some(webp_bitstream_size(kind, data)?);
            }
            b"VP8X" | b"VP8 " | b"VP8L" => return Err(IconError::Malformed),
            _ => (),
        }
    }
    if canvas.is_some() && canvas != raster {
        return Err(IconError::Malformed);
    }
    raster.ok_or(IconError::Malformed)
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
        return Size((header & 0x3fff) + 1, ((header >> 14) & 0x3fff) + 1).checked();
    }
    let width = u16::from_le_bytes(read(data, 6).ok_or(IconError::Malformed)?) & 0x3fff;
    let height = u16::from_le_bytes(read(data, 8).ok_or(IconError::Malformed)?) & 0x3fff;
    Size(width.into(), height.into()).checked()
}
