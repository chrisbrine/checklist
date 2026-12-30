use super::{BoxInfo, MovieIssue, read};

pub(super) fn validate(handler: &[u8; 4], kind: &[u8; 4], entry: &[u8]) -> Result<(), MovieIssue> {
    use MovieIssue::{Malformed, UnsupportedCodec};
    match (handler, kind) {
        (b"vide", b"avc1" | b"avc3") => {
            entry
                .get(78..)
                .and_then(|bytes| codec_box(bytes, b"avcC"))
                .and_then(avc)
                .ok_or(Malformed)?;
        }
        (b"vide", b"hvc1" | b"hev1") => {
            entry
                .get(78..)
                .and_then(|bytes| codec_box(bytes, b"hvcC"))
                .and_then(hevc)
                .ok_or(Malformed)?;
        }
        (b"soun", b"mp4a") => return validate_audio_entry(entry).ok_or(Malformed),
        (b"vide" | b"soun", _) => return Err(UnsupportedCodec),
        _ => return Err(Malformed),
    }
    validate_video_dimensions(entry).ok_or(Malformed)
}

fn validate_audio_entry(entry: &[u8]) -> Option<()> {
    let children = match u16::from_be_bytes(read(entry, 8)?) {
        0 => entry.get(28..),
        1 => entry.get(44..),
        _ => None,
    }?;
    let config = codec_box(children, b"esds")
        .or_else(|| codec_box(codec_box(children, b"wave")?, b"esds"))?;
    aac(config)
}

fn validate_video_dimensions(entry: &[u8]) -> Option<()> {
    let width = u32::from(u16::from_be_bytes(read(entry, 24)?));
    let height = u32::from(u16::from_be_bytes(read(entry, 26)?));
    ((1..=8192).contains(&width) && (1..=8192).contains(&height) && width <= 8_294_400 / height)
        .then_some(())
}

fn codec_box<'a>(mut bytes: &'a [u8], expected: &[u8; 4]) -> Option<&'a [u8]> {
    let mut found = None;
    while !bytes.is_empty() {
        let info = BoxInfo::parse(bytes, bytes.len() as u64, false)?;
        let (part, rest) = bytes.split_at(info.length as usize);
        if &info.kind == expected && found.replace(&part[info.header as usize..]).is_some() {
            return None;
        }
        bytes = rest;
    }
    found
}

fn avc(bytes: &[u8]) -> Option<()> {
    let header = bytes.get(..6)?;
    if header[0] != 1 || header[4] & 0xfc != 0xfc || header[4] & 3 == 2 || header[5] & 0xe0 != 0xe0
    {
        return None;
    }
    let mut bytes = bytes.get(6..)?;
    let sps = header[5] & 0x1f;
    if sps == 0 {
        return None;
    }
    avc_units(&mut bytes, sps, 7)?;
    let (&pps, rest) = bytes.split_first()?;
    if pps == 0 {
        return None;
    }
    bytes = rest;
    avc_units(&mut bytes, pps, 8)?;
    if !bytes.is_empty() {
        // High profiles may append chroma and bit depth fields, then SPS extensions.
        let fields = bytes.get(..4)?;
        if fields[0] & 0xfc != 0xfc || fields[1] & 0xf8 != 0xf8 || fields[2] & 0xf8 != 0xf8 {
            return None;
        }
        bytes = &bytes[4..];
        avc_units(&mut bytes, fields[3], 13)?;
    }
    bytes.is_empty().then_some(())
}

fn avc_units(bytes: &mut &[u8], count: u8, kind: u8) -> Option<()> {
    for _ in 0..count {
        let unit = nal(bytes)?;
        if *unit.first()? & 0x9f != kind {
            return None;
        }
    }
    Some(())
}

fn hevc(bytes: &[u8]) -> Option<()> {
    let header = bytes.get(..23)?;
    if header[0] != 1 || header[21] & 3 == 2 {
        return None;
    }
    let mut bytes = &bytes[23..];
    let mut parameter_sets = 0;
    for _ in 0..header[22] {
        let kind = *bytes.first()? & 0x3f;
        let count = u16::from_be_bytes(read(bytes, 1)?);
        bytes = bytes.get(3..)?;
        validate_hevc_units(&mut bytes, kind, count, &mut parameter_sets)?;
    }
    (bytes.is_empty() && parameter_sets == 0b111).then_some(())
}

fn validate_hevc_units(
    bytes: &mut &[u8],
    kind: u8,
    count: u16,
    parameter_sets: &mut u8,
) -> Option<()> {
    for _ in 0..count {
        let unit = nal(bytes)?;
        if unit.len() < 2 || unit[0] & 0xfe != kind << 1 || unit[1] & 7 == 0 {
            return None;
        }
        if matches!(kind, 32..=34) {
            *parameter_sets |= 1 << (kind - 32);
        }
    }
    Some(())
}

fn nal<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = usize::from(u16::from_be_bytes(read(bytes, 0)?));
    let (unit, rest) = bytes.get(2..)?.split_at_checked(length)?;
    *bytes = rest;
    Some(unit)
}

fn aac(bytes: &[u8]) -> Option<()> {
    let stream = descriptor(bytes.get(4..)?, 3)?;
    // The ES descriptor may carry a priority only. Reject dependent, URL and
    // OCR streams since the input must be self-contained.
    if *stream.get(2)? & 0xe0 != 0 {
        return None;
    }
    let decoder = descriptor(stream.get(3..)?, 4)?;
    if !matches!(decoder.first()?, 0x40 | 0x66..=0x68) || (*decoder.get(1)? >> 2) != 5 {
        return None;
    }
    let config = descriptor(decoder.get(13..)?, 5)?;
    (config.len() >= 2 && matches!(config[0] >> 3, 1..=5 | 29)).then_some(())
}

fn descriptor(bytes: &[u8], tag: u8) -> Option<&[u8]> {
    if *bytes.first()? != tag {
        return None;
    }
    let mut length = 0usize;
    for index in 1..=4 {
        let byte = *bytes.get(index)?;
        length = (length << 7) | usize::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return bytes.get(index + 1..index + 1 + length);
        }
    }
    None
}
