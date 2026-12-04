use super::{IMAGE_BYTES, read};
use zune_core::{bytestream::ZCursor, options::DecoderOptions};

mod icon;
mod png;

pub use icon::{IconError, normalize_project_icon};

const IMAGE_PIXELS: u32 = 16_000_000;

pub fn image(bytes: &[u8]) -> bool {
    if bytes.len() as u64 > IMAGE_BYTES {
        return false;
    }
    if let Some(chunks) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") {
        png::validate_png(chunks).is_some()
    } else if bytes.starts_with(b"\xff\xd8") {
        decode_jpeg(bytes).is_some()
    } else {
        false
    }
}

fn bounded_options(width: u32, height: u32, frames: u32) -> Option<DecoderOptions> {
    let pixels = width.checked_mul(height)?;
    if frames == 0 || pixels == 0 || pixels > IMAGE_PIXELS / frames {
        return None;
    }
    Some(jpeg_options(width, height))
}

fn jpeg_options(width: u32, height: u32) -> DecoderOptions {
    DecoderOptions::new_safe()
        .set_strict_mode(true)
        .set_max_width(width as usize)
        .set_max_height(height as usize)
}

fn decode_jpeg(bytes: &[u8]) -> Option<()> {
    let (width, height) = jpeg(bytes)?;
    let options = bounded_options(width, height, 1)?;
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    if (u32::from(info.width), u32::from(info.height)) != (width, height) {
        return None;
    }
    let size = decoder
        .output_buffer_size()
        .filter(|size| *size <= width as usize * height as usize * 4)?;
    decoder.decode_into(&mut vec![0; size]).ok()
}

fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut rest = bytes.strip_prefix(&[0xff, 0xd8])?;
    let mut dimensions = None;
    let mut seen_scan = false;
    for _ in 0..4096 {
        if rest.first()? != &0xff {
            return None;
        }
        let marker_at = rest.iter().position(|&byte| byte != 0xff)?;
        let (&marker, following) = rest.get(marker_at..)?.split_first()?;
        rest = following;
        match marker {
            0xd9 => {
                return (seen_scan && rest.is_empty())
                    .then_some(dimensions)
                    .flatten();
            }
            0 | 1 | 0xd0..=0xd8 => return None,
            _ => (),
        }
        let length = usize::from(u16::from_be_bytes(read(rest, 0)?));
        if length < 2 {
            return None;
        }
        let (segment, following) = rest.split_at_checked(length)?;
        rest = following;
        if matches!(marker, 0xc0..=0xc2) {
            if dimensions.is_some() {
                return None;
            }
            let height = u16::from_be_bytes(read(segment, 3)?);
            let width = u16::from_be_bytes(read(segment, 5)?);
            dimensions = Some((width.into(), height.into()));
        }
        if marker == 0xda {
            dimensions?;
            // Strict JPEG decode still accepts a scan that reaches EOI before
            // reading an entropy byte. Validate every scan boundary explicitly.
            rest = jpeg_scan_end(rest)?;
            seen_scan = true;
        }
    }
    None
}

fn jpeg_scan_end(mut rest: &[u8]) -> Option<&[u8]> {
    let mut entropy = false;
    loop {
        let marker = rest.iter().position(|&byte| byte == 0xff)?;
        entropy |= marker > 0;
        rest = &rest[marker..];
        let code = rest.iter().position(|&byte| byte != 0xff)?;
        match rest[code] {
            0 => entropy = true, // A stuffed 0xff is data.
            0xd0..=0xd7 if entropy => entropy = false,
            0xd0..=0xd7 => return None,
            _ => return entropy.then_some(rest),
        }
        rest = &rest[code + 1..];
    }
}
