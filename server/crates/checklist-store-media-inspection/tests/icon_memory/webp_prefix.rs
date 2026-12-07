use super::{MEMORY, assert_peak, chunk, webp};
use checklist_store_media_inspection::{
    IconError, PreparedProjectIcon, project_icon_decoded_bytes,
};

#[test]
fn vp8l_full_meta_prefix_range() {
    // A 1024px image has one 4px tile per 16-bit group ID.
    assert_peak(&meta_prefix_lossless(0));
}

#[test]
fn vp8l_refuses_full_meta_prefix_range_at_arena_limit() {
    // At 2048px the opaque output and conversion overlap with the same 65,536 groups.
    assert_preflight_error(meta_prefix_lossless(1), IconError::TooLarge);
}

#[test]
fn vp8l_refuses_truncated_transform_code() {
    assert_preflight_error(
        lossless_container(truncated_control(), 32),
        IconError::Malformed,
    );
}

#[test]
fn vp8x_refuses_truncated_compressed_alpha_code() {
    assert_preflight_error(compressed_alpha(truncated_control()), IconError::Malformed);
}

#[test]
fn vp8x_vp8l_large_exif_keeps_decoder_bookkeeping_reserved() {
    let mut bits = Bits::default();
    bits.write(0, 3);
    bits.group(0, 255);
    let lossless = lossless_container(bits, 1);
    let canvas = [0x08, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let exif = vec![0; 2 * 1024 * 1024];
    assert_peak(&webp(&[
        (b"VP8X", &canvas),
        (b"VP8L", chunk(&lossless, b"VP8L")),
        (b"EXIF", &exif),
    ]));
}

#[test]
fn vp8l_maximum_color_cache() {
    let mut bits = Bits::default();
    bits.write(0, 1); // No transforms.
    bits.cache();
    bits.write(0, 1); // One prefix group.
    bits.group(9, 255);
    let source = lossless_container(bits, 1024);
    // Cache remains live with the RGB output and RGBA conversion raster.
    assert_peak(&source);
    let mut without_cache = Bits::default();
    without_cache.write(0, 3);
    without_cache.group(9, 255);
    let without_cache = lossless_container(without_cache, 1024);
    assert_eq!(
        project_icon_decoded_bytes(&source).unwrap()
            - project_icon_decoded_bytes(&without_cache).unwrap(),
        8192
    );
}

#[test]
fn vp8x_compressed_alpha_with_transforms_and_cache() {
    let mut bits = Bits::default();
    bits.write(1, 1);
    bits.write(0, 2); // Predictor transform.
    bits.write(0, 3); // 4px blocks.
    bits.cache();
    bits.group(0, 255);
    bits.write(0, 1); // End transforms.
    bits.cache();
    bits.meta_prefix_groups(0);
    assert_peak(&compressed_alpha(bits));
}

#[test]
fn vp8l_secondary_prefix_table() {
    let mut bits = Bits::default();
    bits.write(0, 3); // No transforms, cache or meta prefix codes.
    bits.long_green_codes();
    for symbol in [0, 0, 255, 0] {
        bits.single(symbol);
    }
    for _ in 0..32 * 32 {
        bits.write(0, 1); // Green symbol zero, the shortest code.
    }
    let source = lossless_container(bits, 32);
    assert_peak(&source);
    let mut simple = Bits::default();
    simple.write(0, 3);
    simple.group(0, 255);
    let simple = lossless_container(simple, 32);
    assert!(
        project_icon_decoded_bytes(&source).unwrap()
            >= 2048 + project_icon_decoded_bytes(&simple).unwrap()
    );
}

fn assert_preflight_error(source: Vec<u8>, expected: IconError) {
    MEMORY.set(Some((0, 0)));
    let charge = project_icon_decoded_bytes(&source);
    assert_eq!(MEMORY.replace(None), Some((0, 0)));
    assert_eq!(charge, Err(expected));
    assert_eq!(PreparedProjectIcon::prepare(source).err(), Some(expected));
}

fn meta_prefix_lossless(tile_size_bits: u16) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.write(0, 1); // No transforms.
    bits.write(0, 1); // No cache.
    bits.meta_prefix_groups(tile_size_bits);
    lossless_container(bits, 1024 << tile_size_bits)
}

fn truncated_control() -> Bits {
    let mut bits = Bits::default();
    bits.write(1, 1); // Transform follows.
    bits.write(0, 2); // Predictor.
    bits.write(0, 3); // 4px blocks.
    bits.write(0, 1); // No cache.
    bits.write(1, 1); // Simple Huffman code with its symbol bits missing.
    bits
}

fn compressed_alpha(bits: Bits) -> Vec<u8> {
    let vp8 = include_bytes!("../../fixtures/icon-vp8-1024.webp");
    let canvas = [0x10, 0, 0, 0, 255, 3, 0, 255, 3, 0];
    let mut alpha = vec![1];
    alpha.extend_from_slice(&bits.bytes);
    webp(&[
        (b"VP8X", &canvas),
        (b"ALPH", &alpha),
        (b"VP8 ", chunk(vp8, b"VP8 ")),
    ])
}

fn lossless_container(bits: Bits, side: u32) -> Vec<u8> {
    let header = (side - 1) | ((side - 1) << 14);
    let mut payload = vec![0x2f];
    payload.extend_from_slice(&header.to_le_bytes());
    payload.extend_from_slice(&bits.bytes);
    webp(&[(b"VP8L", &payload)])
}

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    offset: u8,
}

impl Bits {
    fn write(&mut self, value: u16, width: u8) {
        for i in 0..width {
            self.write_bit((value >> i) as u8 & 1);
        }
    }

    fn write_bit(&mut self, bit: u8) {
        if self.offset == 0 {
            self.bytes.push(0);
        }
        *self.bytes.last_mut().unwrap() |= bit << self.offset;
        self.offset = (self.offset + 1) % 8;
    }

    fn single(&mut self, symbol: u16) {
        self.write(1, 1);
        self.write(0, 1);
        self.write(u16::from(symbol > 1), 1);
        self.write(symbol, if symbol > 1 { 8 } else { 1 });
    }

    fn group(&mut self, green: u16, alpha: u16) {
        for symbol in [green, 0, 0, alpha, 0] {
            self.single(symbol);
        }
    }

    fn cache(&mut self) {
        self.write(1, 1);
        self.write(11, 4);
    }

    fn meta_prefix_groups(&mut self, tile_size_bits: u16) {
        self.write(1, 1); // Meta prefix codes.
        self.write(tile_size_bits, 3);
        self.write(0, 1); // Entropy image has no cache.
        self.byte_alphabet();
        self.byte_alphabet();
        for symbol in [0, 255, 0] {
            self.single(symbol);
        }
        for id in 0..=u16::MAX {
            self.write((id as u8).reverse_bits().into(), 8);
            self.write(((id >> 8) as u8).reverse_bits().into(), 8);
        }
        for id in 0..=u16::MAX {
            self.group((id as u8).into(), 255);
        }
    }

    fn long_green_codes(&mut self) {
        // Length codes 0..=15 all have four-bit codes.
        self.write(0, 1);
        self.write(15, 4);
        for length in [0, 0, 4, 4, 4, 4, 4, 4, 0, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4] {
            self.write(length, 3);
        }
        for (value, width) in [(1, 1), (1, 3), (14, 4)] {
            self.write(value, width);
        }
        for length in (1_u8..=15).chain([15]) {
            self.write((length.reverse_bits() >> 4).into(), 4);
        }
    }

    // First 256 symbols have fixed width 8. A green alphabet's extra symbols are zero.
    fn byte_alphabet(&mut self) {
        self.write(0, 1);
        self.write(8, 4);
        for length in [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1] {
            self.write(length, 3);
        }
        for (value, width) in [(1, 1), (3, 3), (254, 8)] {
            self.write(value, width);
        }
    }
}
