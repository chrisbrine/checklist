use checklist_store_media_inspection::{
    IconError, normalize_project_icon, project_icon_decoded_bytes,
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

const LOSSY_ALPHA: &[u8] = include_bytes!("../fixtures/icon-lossy-alpha.webp");

struct CountingAllocator;

thread_local! {
    static MEMORY: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

// SAFETY: allocation and deallocation use the same system allocator and layouts.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplies a valid nonzero layout.
        let ptr = unsafe { System.alloc(layout) };
        if ptr.is_null() {
            return ptr;
        }
        record(|live, peak| {
            let live = live + layout.size();
            (live, peak.max(live))
        });
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record(|live, peak| (live - layout.size(), peak));
        // SAFETY: the caller supplies the original pointer and layout.
        unsafe { System.dealloc(ptr, layout) };
    }
}

fn record(update: impl FnOnce(usize, usize) -> (usize, usize)) {
    let _ = MEMORY.try_with(|memory| {
        memory.set(memory.get().map(|(live, peak)| update(live, peak)));
    });
}

fn assert_peak(bytes: &[u8]) {
    measure_decode(bytes).0.unwrap();
}

fn measure_decode(bytes: &[u8]) -> (Result<(), IconError>, usize) {
    MEMORY.set(Some((0, 0)));
    let charge = project_icon_decoded_bytes(bytes);
    let preflight = MEMORY.replace(None).unwrap();
    let reserved = charge.unwrap();
    if bytes.starts_with(b"RIFF") || bytes.starts_with(b"\xff\xd8") {
        assert_eq!(preflight, (0, 0));
    }
    MEMORY.set(Some((0, 0)));
    let output = normalize_project_icon(bytes);
    let (live, peak) = MEMORY.replace(None).unwrap();
    eprintln!("peak {peak} bytes, reservation {reserved} bytes");
    assert_eq!(live, output.as_ref().map_or(0, Vec::capacity));
    assert!(
        peak <= reserved,
        "peak {peak} exceeds reservation {reserved}"
    );
    assert!(reserved <= 48 * 1024 * 1024);
    (output.map(drop), peak)
}

#[test]
fn png_gray() {
    assert_peak(&png(png::ColorType::Grayscale, png::BitDepth::Eight, 257));
}

#[test]
fn png_gray_alpha() {
    assert_peak(&png(
        png::ColorType::GrayscaleAlpha,
        png::BitDepth::Eight,
        257,
    ));
}

#[test]
fn png_rgb() {
    assert_peak(&png(png::ColorType::Rgb, png::BitDepth::Eight, 257));
}

#[test]
fn png_rgba_16_bit_at_limit() {
    assert_peak(&png(png::ColorType::Rgba, png::BitDepth::Sixteen, 2048));
}

#[test]
fn png_indexed_transparency() {
    assert_peak(&png(png::ColorType::Indexed, png::BitDepth::Eight, 257));
}

#[test]
fn png_adam7_rgba_16_bit() {
    assert_peak(include_bytes!("../fixtures/icon-adam7-rgba16.png"));
}

#[test]
fn png_thumbnail_for_incompressible_rgba() {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 256, 256);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    let mut seed = 42_u32;
    let pixels: Vec<_> = (0..256 * 256 * 4)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        })
        .collect();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    assert_peak(&bytes);
}

fn png(color: png::ColorType, depth: png::BitDepth, side: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, side, side);
    encoder.set_color(color);
    encoder.set_depth(depth);
    if color == png::ColorType::Indexed {
        encoder.set_palette(vec![10, 20, 30]);
        encoder.set_trns(vec![123]);
    }
    let mut writer = encoder.write_header().unwrap();
    let sample_bytes = if depth == png::BitDepth::Sixteen {
        2
    } else {
        1
    };
    let pixels = vec![0; (side * side) as usize * color.samples() * sample_bytes];
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    bytes
}

#[test]
fn jpeg_sequential_gray() {
    assert_peak(include_bytes!("../fixtures/icon-gray.jpg"));
}

#[test]
fn jpeg_progressive_color() {
    assert_peak(include_bytes!("../fixtures/icon-progressive.jpg"));
}

#[test]
fn jpeg_progressive_cmyk_at_limit() {
    assert_peak(include_bytes!("../fixtures/icon-progressive-cmyk-2048.jpg"));
}

#[test]
fn jpeg_progressive_cmyk_does_not_charge_ignored_comments_as_decoded_metadata() {
    assert_peak(&jpeg_with_padding(0xfe));
}

#[test]
fn jpeg_progressive_cmyk_does_not_charge_unknown_app1() {
    assert_peak(&jpeg_with_padding(0xe1));
}

#[test]
fn jpeg_progressive_cmyk_does_not_charge_unknown_app2() {
    assert_peak(&jpeg_with_padding(0xe2));
}

#[test]
fn jpeg_progressive_cmyk_does_not_charge_unknown_app13() {
    assert_peak(&jpeg_with_padding(0xed));
}

#[test]
fn jpeg_progressive_cmyk_extended_xmp_assembly_precedes_raster_decode() {
    let input = include_bytes!("../fixtures/icon-progressive-cmyk-2048.jpg");
    let mut bytes = input[..2].to_vec();
    let prefix = b"http://ns.adobe.com/xmp/extension/\0";
    let segment_bytes = 60_000_u32;
    let total_bytes = 36 * segment_bytes;
    let segment_len = (2 + prefix.len() + 32 + 4 + 4 + segment_bytes as usize) as u16;
    for offset in (0..total_bytes).step_by(segment_bytes as usize) {
        bytes.extend_from_slice(&[0xff, 0xe1]);
        bytes.extend_from_slice(&segment_len.to_be_bytes());
        bytes.extend_from_slice(prefix);
        bytes.extend_from_slice(b"0123456789ABCDEF0123456789ABCDEF");
        bytes.extend_from_slice(&total_bytes.to_be_bytes());
        bytes.extend_from_slice(&offset.to_be_bytes());
        bytes.resize(bytes.len() + segment_bytes as usize, b' ');
    }
    bytes.extend_from_slice(&input[2..]);
    assert_peak(&bytes);
}

fn jpeg_with_padding(marker: u8) -> Vec<u8> {
    let input = include_bytes!("../fixtures/icon-progressive-cmyk-2048.jpg");
    let mut bytes = input[..2].to_vec();
    for _ in 0..32 {
        bytes.extend_from_slice(&[0xff, marker, 0xff, 0xff]);
        bytes.resize(bytes.len() + 65_533, 0);
    }
    bytes.extend_from_slice(&input[2..]);
    bytes
}

#[test]
fn jpeg_sequential_multiscan() {
    assert_peak(include_bytes!("../fixtures/icon-sequential-multiscan.jpg"));
}

#[test]
fn vp8_rgb() {
    assert_peak(&webp(&[(b"VP8 ", chunk(LOSSY_ALPHA, b"VP8 "))]));
}

#[test]
fn vp8x_vp8_rgb() {
    let mut canvas = chunk(LOSSY_ALPHA, b"VP8X").to_vec();
    canvas[0] &= !0x10;
    assert_peak(&webp(&[
        (b"VP8X", &canvas),
        (b"VP8 ", chunk(LOSSY_ALPHA, b"VP8 ")),
    ]));
}

#[test]
fn vp8x_vp8_rgba_raw_alpha() {
    let mut alpha = vec![42; 300 * 100 + 1];
    alpha[0] = 0;
    assert_peak(&webp(&[
        (b"VP8X", chunk(LOSSY_ALPHA, b"VP8X")),
        (b"ALPH", &alpha),
        (b"VP8 ", chunk(LOSSY_ALPHA, b"VP8 ")),
    ]));
}

#[test]
fn vp8x_vp8_rgba_compressed_alpha() {
    assert_eq!(chunk(LOSSY_ALPHA, b"ALPH")[0] & 3, 1);
    assert_peak(LOSSY_ALPHA);
}

#[test]
fn vp8l_rgb_at_limit() {
    assert_peak(&lossless(false, 2048));
}

#[test]
fn vp8l_rgba() {
    assert_peak(&lossless(true, 257));
}

#[test]
fn vp8x_vp8l_rgb() {
    assert_extended_lossless(false);
}

#[test]
fn vp8x_vp8l_rgba() {
    assert_extended_lossless(true);
}

fn assert_extended_lossless(alpha: bool) {
    let encoded = lossless(alpha, 257);
    let canvas = [u8::from(alpha) * 0x10, 0, 0, 0, 0, 1, 0, 0, 1, 0];
    assert_peak(&webp(&[
        (b"VP8X", &canvas),
        (b"VP8L", chunk(&encoded, b"VP8L")),
    ]));
}

fn lossless(alpha: bool, side: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    let count = (side * side) as usize;
    let (pixels, color) = if alpha {
        (
            [48, 224, 128, 42].repeat(count),
            image_webp::ColorType::Rgba8,
        )
    } else {
        ([48, 224, 128].repeat(count), image_webp::ColorType::Rgb8)
    };
    image_webp::WebPEncoder::new(&mut bytes)
        .encode(&pixels, side, side, color)
        .unwrap();
    bytes
}

fn webp(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
    for (kind, data) in chunks {
        bytes.extend_from_slice(*kind);
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        if !data.len().is_multiple_of(2) {
            bytes.push(0);
        }
    }
    let len = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    bytes
}

fn chunk<'a>(bytes: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
    let mut rest = &bytes[12..];
    while !rest.is_empty() {
        let len = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
        if &rest[..4] == kind {
            return &rest[8..8 + len];
        }
        rest = &rest[8 + len.next_multiple_of(2)..];
    }
    panic!("fixture does not contain {kind:?}");
}

#[path = "icon_memory/webp_prefix.rs"]
mod webp_prefix;

#[path = "icon_memory/jpeg_layout.rs"]
mod jpeg_layout;

#[path = "icon_memory/png_bomb.rs"]
mod png_bomb;
