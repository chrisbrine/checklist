use super::{IMAGE_BYTES, read};
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};

mod icon;
mod png;

pub use icon::{
    IconError, PreparedProjectIcon, normalize_project_icon, project_icon_decoded_bytes,
};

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
    let frame = jpeg_frame(bytes)?;
    let (width, height) = frame.size;
    let options = bounded_options(width, height, 1)?.jpeg_set_out_colorspace(ColorSpace::RGB);
    icon::check_jpeg_budget(&frame).ok()?;
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    if (u32::from(info.width), u32::from(info.height)) != (width, height) {
        return None;
    }
    let size = decoder
        .output_buffer_size()
        .filter(|size| *size <= width as usize * height as usize * 3)?;
    decoder.decode_into(&mut vec![0; size]).ok()
}

struct JpegFrame<'a> {
    size: (u32, u32),
    components: &'a [u8],
    coefficient_planes: bool,
    metadata_bytes: usize,
}

fn jpeg_frame(bytes: &[u8]) -> Option<JpegFrame<'_>> {
    let mut rest = bytes.strip_prefix(&[0xff, 0xd8])?;
    let mut frame: Option<JpegFrame<'_>> = None;
    let mut seen_scan = false;
    let mut metadata_bytes = 0_usize;
    for _ in 0..4096 {
        if rest.first()? != &0xff {
            return None;
        }
        let marker_at = rest.iter().position(|&byte| byte != 0xff)?;
        let (&marker, following) = rest.get(marker_at..)?.split_first()?;
        rest = following;
        match marker {
            0xd9 => {
                let frame = frame?;
                return (seen_scan && rest.is_empty()).then_some(JpegFrame {
                    metadata_bytes,
                    ..frame
                });
            }
            0 | 1 | 0xd0..=0xd8 => return None,
            0xc0..=0xc2 if frame.is_some() => return None,
            _ => (),
        }
        let length = usize::from(u16::from_be_bytes(read(rest, 0)?));
        if length < 2 {
            return None;
        }
        let (segment, following) = rest.split_at_checked(length)?;
        rest = following;
        metadata_bytes = metadata_bytes.checked_add(jpeg_metadata_charge(marker, &segment[2..]))?;
        if matches!(marker, 0xc0..=0xc2) {
            frame = Some(jpeg_frame_header(segment, marker)?);
        }
        if marker == 0xda {
            let frame = frame.as_mut()?;
            frame.coefficient_planes |= usize::from(*segment.get(2)?) != frame.components.len() / 3;
            // Strict JPEG decode still accepts a scan that reaches EOI before
            // reading an entropy byte. Validate every scan boundary explicitly.
            rest = jpeg_scan_end(rest)?;
            seen_scan = true;
        }
    }
    None
}

fn jpeg_frame_header(segment: &[u8], marker: u8) -> Option<JpegFrame<'_>> {
    let height = u16::from_be_bytes(read(segment, 3)?);
    let width = u16::from_be_bytes(read(segment, 5)?);
    let count = usize::from(*segment.get(7)?);
    let components = segment.get(8..)?;
    if components.len() != count.checked_mul(3)? {
        return None;
    }
    Some(JpegFrame {
        size: (width.into(), height.into()),
        components,
        coefficient_planes: marker == 0xc2,
        metadata_bytes: 0,
    })
}

fn jpeg_metadata_charge(marker: u8, payload: &[u8]) -> usize {
    // zune-jpeg 0.5.15 copies only the recognized application payloads.
    let namespaces: &[&[u8]] = match marker {
        0xe1 => &[
            b"Exif\0\0",
            b"http://ns.adobe.com/xap/1.0/\0",
            b"http://ns.adobe.com/xmp/extension/\0",
        ],
        0xe2 => &[b"ICC_PROFILE\0", b"urn:iso:std:iso:ts:21496:-1\0", b"MPF\0"],
        0xed => &[b"Photoshop 3.0\0"],
        _ => &[],
    };
    payload.len() * usize::from(namespaces.iter().any(|prefix| payload.starts_with(prefix)))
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
