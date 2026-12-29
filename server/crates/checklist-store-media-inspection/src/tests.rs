use super::{MovieIssue, be32, image, movie::Movie, read};
use std::ops::Range;

mod window;

#[test]
fn image_validation_does_not_parse_png_metadata_payloads() {
    const COLOR_AND_TEXT: &[u8] =
        include_bytes!("../../checklist-difftest/fixtures/3Gb/selected-color-text.png");
    const COMPRESSED_TEXT: &[u8] =
        include_bytes!("../../checklist-difftest/fixtures/3Gb/selected-compressed-text.png");
    const OPAQUE_TEXT: &[u8] =
        include_bytes!("../../checklist-difftest/fixtures/3Gb/selected-opaque-text.png");
    assert!(image(COLOR_AND_TEXT));
    // The 1×1 fixture has a text chunk that expands to 4 MiB.
    assert!(image(COMPRESSED_TEXT));
    assert!(
        image(OPAQUE_TEXT),
        "metadata payload is opaque to pixel validation"
    );
    let mut corrupt = COLOR_AND_TEXT.to_vec();
    let data = top(&corrupt, b"iCCP");
    corrupt[data.end] ^= 1;
    assert!(!image(&corrupt), "skipped chunks still require a valid CRC");
}

#[test]
fn image_validates_png_palette_and_transparency() {
    let indexed = png_header(2, 1, 1, 3, 0);
    let data = stored_zlib(&[0, 0b0100_0000]);
    let plte = (b"PLTE", &[255, 0, 0, 0, 255, 0][..]);
    let trns = (b"tRNS", &[0][..]);
    let idat = (b"IDAT", data.as_slice());
    assert!(image(&test_png(&indexed, &[plte, trns, idat])));
    for chunks in [
        vec![(b"PLTE", &[0; 4][..]), idat],
        vec![(b"PLTE", &[0; 9][..]), idat],
        vec![plte, (b"tRNS", &[0; 3][..]), idat],
        vec![trns, plte, idat],
        vec![plte, plte, idat],
        vec![idat],
    ] {
        assert!(!image(&test_png(&indexed, &chunks)), "{chunks:?}");
    }

    let gray = png_header(1, 1, 8, 0, 0);
    assert!(image(&test_png(&gray, &[(b"tRNS", &[0; 2]), idat])));
    assert!(!image(&test_png(&gray, &[trns, idat])));
    assert!(!image(&test_png(&gray, &[plte, idat])));

    let rgb = png_header(1, 1, 8, 2, 0);
    let data = stored_zlib(&[0; 4]);
    let idat = (b"IDAT", data.as_slice());
    let trns = (b"tRNS", &[0; 6][..]);
    assert!(image(&test_png(&rgb, &[plte, trns, idat])));
    assert!(!image(&test_png(&rgb, &[trns, plte, idat])));
    assert!(!image(&test_png(&rgb, &[(b"tRNS", &[0; 5]), idat])));

    let alpha = png_header(1, 1, 8, 6, 0);
    let data = stored_zlib(&[0; 5]);
    let idat = (b"IDAT", data.as_slice());
    assert!(image(&test_png(&alpha, &[plte, idat])));
    assert!(!image(&test_png(&alpha, &[trns, idat])));
}

#[test]
fn image_checks_png_chunk_order_and_header_fields() {
    let header = png_header(1, 1, 8, 0, 0);
    let data = stored_zlib(&[0, 0]);
    let first = (b"IDAT", &data[..data.len() - 1]);
    let last = (b"IDAT", &data[data.len() - 1..]);
    let empty = (b"IDAT", &[][..]);
    let text = (b"tEXt", b"note\0after the image".as_slice());
    assert!(image(&test_png(
        &header,
        &[empty, first, empty, last, text]
    )));
    for chunks in [
        vec![first, text, last],
        vec![empty, text, first, last],
        vec![first, last, (b"tRNS", &[0; 2][..])],
        vec![first, last, (b"ABCD", &[][..])],
        vec![first, last, (b"abca", &[][..])],
        vec![first, last, (b"IHDR", header.as_slice())],
        vec![first, last, (b"IEND", &[][..])],
    ] {
        assert!(!image(&test_png(&header, &chunks)), "{chunks:?}");
    }
    let mut trailing = test_png(&header, &[first, last]);
    trailing.push(0);
    assert!(!image(&trailing));

    for (index, value) in [(3, 0), (7, 0), (8, 3), (9, 1), (10, 1), (11, 1), (12, 2)] {
        let mut invalid = header;
        invalid[index] = value;
        assert!(
            !image(&test_png(&invalid, &[first, last])),
            "IHDR byte {index}"
        );
    }
}

#[test]
fn image_requires_exact_png_scanlines() {
    let header = png_header(1, 1, 8, 0, 0);
    for (raw, valid) in [
        (&[0, 99][..], true),
        (&[0][..], false),
        (&[0; 32768][..], false),
        (&[5, 99][..], false),
    ] {
        let data = stored_zlib(raw);
        assert_eq!(
            image(&test_png(&header, &[(b"IDAT", &data)])),
            valid,
            "{} bytes",
            raw.len()
        );
    }
    let mut data = stored_zlib(&[0, 0]);
    *data.last_mut().unwrap() ^= 1;
    assert!(!image(&test_png(&header, &[(b"IDAT", &data)])));
}

#[test]
fn image_checks_adam7_pass_sizes_and_filters() {
    let header = png_header(5, 5, 8, 0, 1);
    // For 5×5, pass widths are 1, 1, 2, 1, 3, 2, 5 and heights are 1, 1, 1, 2, 1, 3, 2.
    let mut raw = [0; 36];
    raw[30] = 4;
    let data = stored_zlib(&raw);
    assert!(image(&test_png(&header, &[(b"IDAT", &data)])));
    raw[30] = 5;
    let data = stored_zlib(&raw);
    assert!(!image(&test_png(&header, &[(b"IDAT", &data)])));
    let data = stored_zlib(&raw[..35]);
    assert!(!image(&test_png(&header, &[(b"IDAT", &data)])));

    // A 3×1, one-bit image has three one-pixel passes and no rows in the other four.
    let header = png_header(3, 1, 1, 0, 1);
    let data = stored_zlib(&[0; 6]);
    assert!(image(&test_png(&header, &[(b"IDAT", &data)])));
}

fn png_header(width: u32, height: u32, depth: u8, color: u8, interlace: u8) -> [u8; 13] {
    let mut header = [0; 13];
    header[..4].copy_from_slice(&width.to_be_bytes());
    header[4..8].copy_from_slice(&height.to_be_bytes());
    header[8..].copy_from_slice(&[depth, color, 0, 0, interlace]);
    header
}

fn test_png(header: &[u8; 13], chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in std::iter::once((b"IHDR", header.as_slice()))
        .chain(chunks.iter().copied())
        .chain(std::iter::once((b"IEND", &[][..])))
    {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        png.extend_from_slice(&crc32fast::hash(&png[start..]).to_be_bytes());
    }
    png
}

fn stored_zlib(raw: &[u8]) -> Vec<u8> {
    let length = u16::try_from(raw.len()).unwrap();
    let mut data = vec![0x78, 0x01, 0x01]; // zlib header and one final uncompressed block
    data.extend_from_slice(&length.to_le_bytes());
    data.extend_from_slice(&(!length).to_le_bytes());
    data.extend_from_slice(raw);
    let (a, b) = raw.iter().fold((1u32, 0u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65521;
        (a, (b + a) % 65521)
    });
    data.extend_from_slice(&((b << 16) | a).to_be_bytes());
    data
}

#[test]
fn image_rejects_corrupt_png_image_data_and_accepts_large_valid_png() {
    let original = include_bytes!("../../checklist-difftest/fixtures/3Gb/selected-large.png");
    assert!(original.len() > 1024 * 1024);
    assert!(image(original));
    let mut broken = original.to_vec();
    let data = top(&broken, b"IDAT");
    broken[data.clone()].fill(0);
    let crc = crc32fast::hash(&broken[data.start - 4..data.end]);
    broken[data.end..data.end + 4].copy_from_slice(&crc.to_be_bytes());
    assert!(!image(&broken));
}

#[test]
fn image_requires_jpeg_entropy_data_even_with_end_marker() {
    let original = include_bytes!("../../checklist-difftest/fixtures/3Gb/selected-check.jpg");
    assert!(image(original));
    let scan = original
        .windows(2)
        .position(|bytes| bytes == [0xff, 0xda])
        .unwrap();
    let end = scan + 2 + usize::from(u16::from_be_bytes(read(original, scan + 2).unwrap()));
    let mut broken = original[..end].to_vec();
    broken.extend_from_slice(&[0xff, 0xd9]);
    assert!(!image(&broken));
    let mut concatenated = original.to_vec();
    concatenated.extend_from_slice(original);
    assert!(!image(&concatenated));
}

fn top(file: &[u8], kind: &[u8; 4]) -> Range<usize> {
    let marker = file.windows(4).position(|bytes| bytes == kind).unwrap();
    let start = marker - 4;
    let end = start + be32(file, start).unwrap() as usize;
    marker + 4..end
}

#[test]
fn movie_requires_supported_local_nonempty_sample_tables() {
    const FILE: &[u8] = include_bytes!("../../checklist-difftest/fixtures/3Gb/selected-avc.mp4");
    let movie = top(FILE, b"moov");
    let payload = top(FILE, b"mdat");
    let data: Vec<_> = std::iter::once(payload.start as u64..payload.end as u64).collect();
    let original = &FILE[movie];
    assert!(Movie::validate(original, &data).is_ok());
    for (kind, offset, change, fault) in [
        (b"stsd", 16, *b"junk", MovieIssue::UnsupportedCodec),
        (b"stsz", 12, [0; 4], MovieIssue::Malformed),
        (b"stco", 12, [0; 4], MovieIssue::Malformed),
    ] {
        let mut broken = original.to_vec();
        let at = broken.windows(4).position(|bytes| bytes == kind).unwrap() + offset;
        broken[at..at + 4].copy_from_slice(&change);
        assert_eq!(Movie::validate(&broken, &data), Err(fault), "{kind:?}");
    }
}

#[test]
fn movie_accepts_local_hevc_with_aac() {
    const FILE: &[u8] =
        include_bytes!("../../checklist-difftest/fixtures/3Gb/selected-hevc-aac.mp4");
    let movie = top(FILE, b"moov");
    let payload = top(FILE, b"mdat");
    assert!(
        Movie::validate(
            &FILE[movie],
            std::slice::from_ref(&(payload.start as u64..payload.end as u64)),
        )
        .is_ok()
    );
}

#[test]
fn movie_rejects_invalid_tkhd_version_and_duplicate_tkhd_or_hdlr() {
    const FILE: &[u8] = include_bytes!("../../checklist-difftest/fixtures/3Gb/selected-avc.mp4");
    let movie = top(FILE, b"moov");
    let payload = top(FILE, b"mdat");
    let range = payload.start as u64..payload.end as u64;
    let data = [range];
    let original = &FILE[movie];

    for bad_version in [2u8, 255u8] {
        let mut bad = original.to_vec();
        let tkhd_at = bad.windows(4).position(|b| b == b"tkhd").unwrap();
        bad[tkhd_at + 4] = bad_version;
        assert_eq!(
            Movie::validate(&bad, &data),
            Err(MovieIssue::Malformed),
            "tkhd version {bad_version} must fail"
        );
    }

    let dup_tkhd = duplicate_box_in(original, b"trak", b"tkhd");
    assert_eq!(
        Movie::validate(&dup_tkhd, &data),
        Err(MovieIssue::Malformed),
        "duplicate tkhd must fail"
    );

    let dup_hdlr = duplicate_box_in(original, b"mdia", b"hdlr");
    assert_eq!(
        Movie::validate(&dup_hdlr, &data),
        Err(MovieIssue::Malformed),
        "duplicate hdlr must fail"
    );
}

fn duplicate_box_in(moov: &[u8], parent: &[u8; 4], child: &[u8; 4]) -> Vec<u8> {
    let child_kind = moov.windows(4).position(|b| b == child).unwrap();
    let child_start = child_kind - 4;
    let child_len = be32(moov, child_start).unwrap() as usize;
    let child_bytes = &moov[child_start..child_start + child_len];

    let mut out = Vec::with_capacity(moov.len() + child_len);
    out.extend_from_slice(&moov[..child_start + child_len]);
    out.extend_from_slice(child_bytes);
    out.extend_from_slice(&moov[child_start + child_len..]);

    for ancestor in [b"trak", parent] {
        grow_ancestor_box(&mut out, ancestor, child_start, child_len as u32);
        if ancestor == parent {
            break;
        }
    }
    out
}

fn grow_ancestor_box(out: &mut [u8], ancestor: &[u8; 4], before: usize, delta: u32) {
    let Some(pos) = out.windows(4).position(|b| b == ancestor) else {
        return;
    };
    let start = pos - 4;
    if start < before {
        let old_len = be32(out, start).unwrap();
        out[start..start + 4].copy_from_slice(&(old_len + delta).to_be_bytes());
    }
}
