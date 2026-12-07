use super::super::png::png_chunk;
use super::*;
use std::io::Cursor;

const PROGRESSIVE_JPEG: &[u8] = include_bytes!("../../../fixtures/icon-progressive.jpg");
const GRAY_JPEG: &[u8] = include_bytes!("../../../fixtures/icon-gray.jpg");
const LOSSLESS_WEBP: &[u8] = include_bytes!("../../../fixtures/icon-lossless.webp");
const LOSSY_WEBP: &[u8] = include_bytes!("../../../fixtures/icon-lossy-alpha.webp");
const ANIMATED_WEBP: &[u8] = include_bytes!("../../../fixtures/icon-animated.webp");

#[test]
fn icon_png_normalizes_size_and_strips_metadata() {
    let input = fixture_png(Size(512, 128), false);
    let output = normalize_project_icon(&input).unwrap();
    let pixels = assert_thumbnail(&output, Size(256, 64));
    assert_eq!(&pixels[..4], [121, 33, 210, 255]);
    assert_eq!(normalize_project_icon(&output).unwrap(), output);
}

#[test]
fn icon_png_accepts_the_exact_decoded_byte_limit() {
    let input = fixture_png(Size(MAX_EDGE, MAX_EDGE), false);
    let output = normalize_project_icon(&input).unwrap();
    assert!(project_icon_decoded_bytes(&input).unwrap() >= 16 * 1024 * 1024);
    assert_thumbnail(&output, Size(256, 256));
}

#[test]
fn icon_refuses_decoded_byte_limit_before_allocating_a_raster() {
    let mut png = fixture_png(Size(1, 1), false);
    png[16..20].copy_from_slice(&MAX_EDGE.to_be_bytes());
    png[20..24].copy_from_slice(&(MAX_EDGE + 1).to_be_bytes());
    let crc = crc32fast::hash(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());

    let sof = PROGRESSIVE_JPEG
        .windows(2)
        .position(|bytes| bytes == [0xff, 0xc2])
        .unwrap();
    let mut jpeg = PROGRESSIVE_JPEG.to_vec();
    jpeg[sof + 5..sof + 7].copy_from_slice(&2049_u16.to_be_bytes());
    jpeg[sof + 7..sof + 9].copy_from_slice(&2048_u16.to_be_bytes());

    let mut lossless = LOSSLESS_WEBP.to_vec();
    let header = u32::from_le_bytes(lossless[21..25].try_into().unwrap());
    let header = (header & 0xf000_0000) | (2048 << 14) | 2047;
    lossless[21..25].copy_from_slice(&header.to_le_bytes());

    let mut canvas = LOSSY_WEBP.to_vec();
    canvas[24..27].copy_from_slice(&[255, 7, 0]);
    canvas[27..30].copy_from_slice(&[0, 8, 0]);
    let start = LOSSY_WEBP
        .windows(4)
        .position(|bytes| bytes == b"VP8 ")
        .unwrap()
        + 8;
    let mut lossy = LOSSY_WEBP.to_vec();
    lossy[start + 6..start + 8].copy_from_slice(&2048_u16.to_le_bytes());
    lossy[start + 8..start + 10].copy_from_slice(&2049_u16.to_le_bytes());

    for (source, format) in [png, jpeg, lossless, canvas, lossy]
        .into_iter()
        .zip(["PNG", "JPEG", "VP8L", "VP8X", "VP8"])
    {
        assert_eq!(
            project_icon_decoded_bytes(&source),
            Err(IconError::Dimensions),
            "{format} header"
        );
        assert_eq!(normalize_project_icon(&source), Err(IconError::Dimensions));
    }
}

#[test]
fn icon_png_resamples_transparency_without_leaking_hidden_color() {
    let mut input = Vec::new();
    let mut encoder = png::Encoder::new(&mut input, 512, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    let samples = [255, 0, 0, 255, 0, 0, 255, 0].repeat(256);
    writer.write_image_data(&samples).unwrap();
    writer.finish().unwrap();
    let output = normalize_project_icon(&input).unwrap();
    let pixels = assert_thumbnail(&output, Size(256, 1));
    assert!(
        pixels
            .chunks_exact(4)
            .all(|pixel| pixel == [255, 0, 0, 128])
    );
    assert_eq!(normalize_project_icon(&output).unwrap(), output);
}

#[test]
fn icon_jpeg_normalizes_progressive_and_grayscale_and_applies_orientation() {
    let gray = normalize_project_icon(GRAY_JPEG).unwrap();
    let pixels = assert_thumbnail(&gray, Size(4, 2));
    assert_eq!(&pixels[..4], [112, 112, 112, 255]);

    let oriented = jpeg_with_orientation(PROGRESSIVE_JPEG);
    let output = normalize_project_icon(&oriented).unwrap();
    let pixels = assert_thumbnail(&output, Size(85, 256));
    assert!(pixels[0] > pixels[2], "red must be at the top");
    let bottom = &pixels[pixels.len() - 4..];
    assert!(bottom[0] < bottom[2], "blue must be at the bottom");
}

#[test]
fn icon_webp_normalizes_lossless_and_extended_lossy_alpha() {
    let mut input = Vec::new();
    image_webp::WebPEncoder::new(&mut input)
        .encode(
            &[48, 224, 128, 255].repeat(2048 * 16),
            2048,
            16,
            image_webp::ColorType::Rgba8,
        )
        .unwrap();
    let lossless = normalize_project_icon(&input).unwrap();
    let pixels = assert_thumbnail(&lossless, Size(256, 2));
    assert_eq!(&pixels[..4], [48, 224, 128, 255]);
    let lossy = normalize_project_icon(LOSSY_WEBP).unwrap();
    let pixels = assert_thumbnail(&lossy, Size(256, 85));
    assert_eq!(pixels[3], 255);
    assert_eq!(&pixels[(255 * 4)..(256 * 4)], [0; 4]);
}

#[test]
fn icon_png_accepts_five_mib_and_refuses_one_more_byte() {
    let mut input = fixture_png(Size(1, 1), false);
    // A valid, discardable ancillary chunk immediately before IEND.
    let iend = input.split_off(input.len() - 12);
    let payload = vec![0; MAX_BYTES - input.len() - iend.len() - 12];
    write_png_chunk(&mut input, b"zzZz", &payload);
    input.extend_from_slice(&iend);
    assert_eq!(input.len(), MAX_BYTES);
    assert!(normalize_project_icon(&input).is_ok());
    input.push(0);
    assert_eq!(normalize_project_icon(&input), Err(IconError::TooLarge));
}

#[test]
fn icon_refuses_over_limit_dimensions_in_each_raster_header() {
    let png = fixture_png(Size(1, MAX_EDGE + 1), false);
    let sof = PROGRESSIVE_JPEG
        .windows(2)
        .position(|bytes| bytes == [0xff, 0xc2])
        .unwrap();
    let mut jpeg = PROGRESSIVE_JPEG.to_vec();
    jpeg[sof + 7..sof + 9].copy_from_slice(&2049_u16.to_be_bytes());

    let mut lossless = LOSSLESS_WEBP.to_vec();
    let header = u32::from_le_bytes(lossless[21..25].try_into().unwrap());
    let header = (header & !0x3fff) | 2048;
    lossless[21..25].copy_from_slice(&header.to_le_bytes());
    let mut canvas = LOSSY_WEBP.to_vec();
    canvas[24..27].copy_from_slice(&[0, 8, 0]);
    let mut lossy = LOSSY_WEBP.to_vec();
    let start = LOSSY_WEBP
        .windows(4)
        .position(|bytes| bytes == b"VP8 ")
        .unwrap()
        + 8;
    lossy[start + 6..start + 8].copy_from_slice(&2049_u16.to_le_bytes());

    for source in [png, jpeg, lossless, canvas, lossy] {
        assert_eq!(
            project_icon_decoded_bytes(&source),
            Err(IconError::Dimensions)
        );
        assert_eq!(normalize_project_icon(&source), Err(IconError::Dimensions));
    }
}

#[test]
fn icon_refuses_animation_in_png_and_webp() {
    let apng = fixture_png(Size(2, 2), true);
    assert_eq!(normalize_project_icon(&apng), Err(IconError::Animated));
    assert_eq!(
        normalize_project_icon(ANIMATED_WEBP),
        Err(IconError::Animated)
    );
    let mut unmarked_animation = ANIMATED_WEBP.to_vec();
    unmarked_animation[20] &= !2;
    assert_eq!(
        normalize_project_icon(&unmarked_animation),
        Err(IconError::Animated)
    );
}

#[test]
fn icon_refuses_non_images_vector_and_unsupported_raster() {
    for source in [
        b"".as_slice(),
        b"<svg xmlns='http://www.w3.org/2000/svg'/>",
        b"GIF89a",
        b"%PDF-1.7",
    ] {
        assert_eq!(normalize_project_icon(source), Err(IconError::Unsupported));
    }
}

#[test]
fn icon_refuses_corrupt_truncated_and_trailing_png_jpeg_and_webp() {
    let png = fixture_png(Size(1, 1), false);
    for source in [&png, PROGRESSIVE_JPEG, LOSSY_WEBP, LOSSLESS_WEBP] {
        assert_eq!(
            normalize_project_icon(&source[..source.len() - 1]),
            Err(IconError::Malformed)
        );
        let mut trailing = source.to_vec();
        trailing.push(0);
        assert_eq!(normalize_project_icon(&trailing), Err(IconError::Malformed));
    }
    let mut forged = LOSSY_WEBP.to_vec();
    forged[24] ^= 1;
    assert_eq!(normalize_project_icon(&forged), Err(IconError::Malformed));
    let mut wrong_checksum = png;
    *wrong_checksum.last_mut().unwrap() ^= 1;
    assert_eq!(
        normalize_project_icon(&wrong_checksum),
        Err(IconError::Malformed)
    );
}

fn fixture_png(Size(width, height): Size, animated: bool) -> Vec<u8> {
    let mut output = Vec::new();
    let mut encoder = png::Encoder::new(&mut output, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder
        .add_text_chunk("source".into(), "fixture metadata".into())
        .unwrap();
    if animated {
        encoder.set_animated(2, 0).unwrap();
    }
    let mut writer = encoder.write_header().unwrap();
    let pixels = if width * height > 1_000_000 {
        vec![0; (width * height * 3) as usize]
    } else {
        [121, 33, 210].repeat((width * height) as usize)
    };
    writer.write_image_data(&pixels).unwrap();
    if animated {
        writer.write_image_data(&pixels).unwrap();
    }
    writer.finish().unwrap();
    output
}

fn assert_thumbnail(bytes: &[u8], size: Size) -> Vec<u8> {
    let mut chunks = bytes.strip_prefix(PNG).unwrap();
    while !chunks.is_empty() {
        let (chunk, _) = png_chunk(&mut chunks).unwrap();
        assert!(matches!(&chunk, b"IHDR" | b"IDAT" | b"IEND"), "{chunk:?}");
    }
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(Size(frame.width, frame.height), size);
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    pixels
}

fn jpeg_with_orientation(input: &[u8]) -> Vec<u8> {
    let tiff = [
        b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut output = input[..2].to_vec();
    output.extend_from_slice(&[0xff, 0xe1, 0, 34]);
    output.extend_from_slice(b"Exif\0\0");
    output.extend_from_slice(&tiff);
    output.extend_from_slice(&input[2..]);
    output
}

fn write_png_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let mut checksum = crc32fast::Hasher::new();
    checksum.update(kind);
    checksum.update(data);
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(kind);
    output.extend_from_slice(data);
    output.extend_from_slice(&checksum.finalize().to_be_bytes());
}
