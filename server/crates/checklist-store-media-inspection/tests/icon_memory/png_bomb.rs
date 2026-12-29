use super::MEMORY;
use checklist_store_media_inspection::image;

fn build_1x16m_rgba16_png(last_row_filter: u8) -> Vec<u8> {
    const HEIGHT: u32 = 16_000_000;
    const ROW_BYTES: usize = 9; // 1 filter byte + 1 pixel * 8 bytes (16-bit RGBA)
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = [0u8; 13];
    ihdr[..4].copy_from_slice(&1u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&HEIGHT.to_be_bytes());
    ihdr[8..].copy_from_slice(&[16, 6, 0, 0, 0]);
    push_chunk(&mut png, b"IHDR", &ihdr);
    let compressed = deflate_zeros_then_row((HEIGHT as usize - 1) * ROW_BYTES, last_row_filter);
    push_chunk(&mut png, b"IDAT", &compressed);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32fast::hash(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: vec![0x78, 0x01],
            acc: 0,
            bits: 0,
        }
    }

    fn put_lsb(&mut self, val: u32, count: u32) {
        self.acc |= u64::from(val) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.out.push((self.acc & 0xff) as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    fn put_msb(&mut self, val: u32, count: u32) {
        let rev = val.reverse_bits() >> (32 - count);
        self.put_lsb(rev, count);
    }

    fn lit(&mut self, byte: u8) {
        // Fixed Huffman code for literal 0..=143: 8 bits, 00110000 + byte.
        self.put_msb(0b0011_0000 + u32::from(byte), 8);
    }

    fn match_258_dist1(&mut self) {
        // Fixed Huffman: length 258 = symbol 285 -> 8-bit code 11000101 (0xC5), 0 extra bits.
        // Distance 1 = symbol 0 -> 5-bit code 00000, 0 extra bits.
        self.put_msb(0b1100_0101, 8);
        self.put_msb(0, 5);
    }

    fn finish(mut self, adler: u32) -> Vec<u8> {
        // End-of-block symbol 256 -> 7-bit code 0000000.
        self.put_msb(0, 7);
        if self.bits > 0 {
            self.out.push((self.acc & 0xff) as u8);
        }
        self.out.extend_from_slice(&adler.to_be_bytes());
        self.out
    }
}

fn deflate_zeros_then_row(zero_bytes: usize, filter: u8) -> Vec<u8> {
    let mut w = BitWriter::new();
    // BFINAL = 1, BTYPE = 01 (fixed Huffman).
    w.put_lsb(1, 1);
    w.put_lsb(1, 2);
    w.lit(0);
    let mut rem = zero_bytes - 1;
    while rem >= 258 {
        w.match_258_dist1();
        rem -= 258;
    }
    for _ in 0..rem {
        w.lit(0);
    }
    w.lit(filter);
    for _ in 0..8 {
        w.lit(0);
    }
    // Adler-32 over `zero_bytes` zeros followed by `[filter, 0, 0, 0, 0, 0, 0, 0, 0]`:
    // Initial a = 1, b = 0; each 0 byte adds a (=1) to b, so after `zero_bytes` zeros
    // a = 1, b = zero_bytes % 65521.
    const MOD: u64 = 65_521;
    let mut a = 1u64;
    let mut b = (zero_bytes as u64) % MOD;
    a = (a + u64::from(filter)) % MOD;
    b = (b + a) % MOD;
    b = (b + 8 * a) % MOD;
    let adler = ((b as u32) << 16) | (a as u32);
    w.finish(adler)
}

#[test]
fn png_bomb_1x16m_rgba16_validates_in_constant_memory() {
    let valid_bomb = build_1x16m_rgba16_png(0);
    assert!(
        valid_bomb.len() < 1024 * 1024,
        "crafted 1x16M PNG should compress tightly (<1 MiB for 137 MiB raw): {} bytes",
        valid_bomb.len()
    );

    MEMORY.set(Some((0, 0)));
    let accepted = image(&valid_bomb);
    let (live, peak) = MEMORY.replace(None).unwrap();
    eprintln!(
        "1x16M RGBA16 PNG bomb: encoded={} bytes, raw=144000000 bytes, peak_alloc={peak} bytes",
        valid_bomb.len()
    );
    assert!(accepted, "valid 1x16M RGBA16 PNG must pass");
    assert_eq!(live, 0);
    assert!(
        peak < 256 * 1024,
        "streaming inflate must stay O(1) (<256 KiB), observed {peak} bytes"
    );

    let bad_filter_bomb = build_1x16m_rgba16_png(5);
    assert!(bad_filter_bomb.len() < 1024 * 1024);
    MEMORY.set(Some((0, 0)));
    let rejected = image(&bad_filter_bomb);
    let (live, peak) = MEMORY.replace(None).unwrap();
    assert!(
        !rejected,
        "invalid filter byte on final row of 1x16M PNG must fail"
    );
    assert_eq!(live, 0);
    assert!(
        peak < 256 * 1024,
        "rejecting 1x16M PNG bomb must stay O(1) (<256 KiB), observed {peak} bytes"
    );
}

#[test]
fn decode_jpeg_enforces_decode_budget_before_allocating() {
    let source = include_bytes!("../../fixtures/icon-progressive-cmyk-2048.jpg");
    let mut over_budget = source[..2].to_vec();
    for component in 1..=50 {
        over_budget.extend_from_slice(b"\xff\xe2\xff\xffICC_PROFILE\0");
        over_budget.extend_from_slice(&[component, 50]);
        over_budget.resize(over_budget.len() + 65_519, 0);
    }
    over_budget.extend_from_slice(&source[2..]);

    MEMORY.set(Some((0, 0)));
    let accepted = image(&over_budget);
    let allocations = MEMORY.replace(None);
    assert!(!accepted, "over-budget JPEG must be rejected by image()");
    assert_eq!(
        allocations,
        Some((0, 0)),
        "DECODE_BUDGET refusal must happen before raster allocation"
    );
}
