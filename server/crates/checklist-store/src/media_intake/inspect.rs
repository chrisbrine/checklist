//! Byte-only probes for PCM, bounded images and self-contained ISO movies.
//! No format can open a path, network connection, or nested decoder.

use object_store::{GetOptions, ObjectStore, path::Path};
use std::ops::Range;
use zune_core::{bytestream::ZCursor, options::DecoderOptions};
use zune_png as miniz_oxide;

const HEADER_LIMIT: u64 = 256;
const METADATA_LIMIT: u64 = 4 * 1024 * 1024;
pub(super) const IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const IMAGE_PIXELS: u32 = 16_000_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum MovieIssue {
    Malformed,
    UnsupportedCodec,
}

pub(super) struct Source<'a> {
    pub(super) bucket: &'a checklist_objects::s3::Bucket,
    pub(super) path: &'a Path,
    pub(super) etag: &'a str,
    pub(super) size: u64,
}

impl Source<'_> {
    pub(super) async fn read(&self, offset: u64, count: u64) -> Option<Vec<u8>> {
        let end = offset.checked_add(count)?;
        if count == 0 || count > IMAGE_BYTES || end > self.size {
            return None;
        }
        let object = self
            .bucket
            .get_opts(
                self.path,
                GetOptions {
                    if_match: Some(self.etag.into()),
                    range: Some((offset..end).into()),
                    ..GetOptions::default()
                },
            )
            .await
            .ok()?;
        if object.meta.size != self.size
            || object.meta.e_tag.as_deref() != Some(self.etag)
            || object.range != (offset..end)
        {
            return None;
        }
        let mut stream = object.into_stream();
        let mut output = Vec::with_capacity(count as usize);
        use futures_util::TryStreamExt;
        while let Some(part) = stream.try_next().await.ok()? {
            if output.len().checked_add(part.len())? > count as usize {
                return None;
            }
            output.extend_from_slice(&part);
        }
        (output.len() == count as usize).then_some(output)
    }

    pub(super) async fn wave(&self, beginning: &[u8]) -> Option<()> {
        if beginning.get(0..4)? != b"RIFF"
            || beginning.get(8..12)? != b"WAVE"
            || u64::from(u32::from_le_bytes(read(beginning, 4)?)).checked_add(8)? != self.size
        {
            return None;
        }
        let mut offset = 12;
        let mut format = None;
        let mut payload = None;
        for _ in 0..HEADER_LIMIT {
            if offset == self.size {
                let (alignment, rate) = format?;
                let bytes = payload?;
                return (bytes > 0 && bytes % alignment == 0 && bytes <= rate * 1800).then_some(());
            }
            let header = self.read(offset, 8).await?;
            let bytes = u64::from(u32::from_le_bytes(read(&header, 4)?));
            let start = offset.checked_add(8)?;
            offset = start.checked_add(bytes)?.checked_add(bytes % 2)?;
            if offset > self.size {
                return None;
            }
            match &header[..4] {
                b"fmt " if format.is_none() && bytes >= 16 => {
                    format = Some(wave_format(&self.read(start, 16).await?)?);
                }
                b"data" if payload.is_none() => payload = Some(bytes),
                b"fmt " | b"data" => return None,
                _ => (),
            }
        }
        None
    }

    pub(super) async fn movie(&self) -> Option<Result<(), MovieIssue>> {
        let mut offset = 0;
        let mut movie: Option<Vec<u8>> = None;
        let mut data = Vec::new();
        for _ in 0..HEADER_LIMIT {
            if offset == self.size {
                return Some(Movie::validate(&movie?, &data));
            }
            let header = self.read(offset, (self.size - offset).min(16)).await?;
            let info = BoxInfo::parse(&header, self.size - offset, true)?;
            let body = offset.checked_add(info.header)?;
            let length = info.length - info.header;
            if offset == 0 {
                if &info.kind != b"ftyp" || length < 8 {
                    return None;
                }
                let brand = self.read(body, 4).await?;
                if !matches!(
                    brand.as_slice(),
                    b"isom"
                        | b"iso2"
                        | b"iso4"
                        | b"iso5"
                        | b"iso6"
                        | b"mp41"
                        | b"mp42"
                        | b"avc1"
                        | b"M4V "
                        | b"M4VH"
                        | b"M4VP"
                        | b"qt  "
                ) {
                    return None;
                }
            }
            match &info.kind {
                b"moov" if movie.is_none() && length <= METADATA_LIMIT => {
                    movie = Some(self.read(body, length).await?);
                }
                b"moov" | b"rmra" | b"rmda" | b"cmov" | b"moof" | b"mvex" | b"sidx" => return None,
                b"mdat" if length != 0 => data.push(body..body.checked_add(length)?),
                _ => (),
            }
            offset = offset.checked_add(info.length)?;
        }
        None
    }
}

fn read<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn wave_format(bytes: &[u8]) -> Option<(u64, u64)> {
    let word = |at| read(bytes, at).map(u16::from_le_bytes).map(u64::from);
    let dword = |at| read(bytes, at).map(u32::from_le_bytes).map(u64::from);
    let channels = word(2)?;
    let rate = dword(4)?;
    let width = word(14)?;
    let alignment = word(12)?;
    let bytes_per_second = dword(8)?;
    (word(0)? == 1
        && (1..=2).contains(&channels)
        && (1..=192_000).contains(&rate)
        && matches!(width, 8 | 16 | 24 | 32)
        && alignment == channels * width / 8
        && bytes_per_second == rate * alignment)
        .then_some((alignment, bytes_per_second))
}

pub(super) fn image(bytes: &[u8]) -> bool {
    if bytes.len() as u64 > IMAGE_BYTES {
        return false;
    }
    if let Some(chunks) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") {
        validate_png(chunks).is_some()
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
    Some(
        DecoderOptions::new_safe()
            .set_strict_mode(true)
            .set_max_width(width as usize)
            .set_max_height(height as usize),
    )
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

fn validate_png(mut chunks: &[u8]) -> Option<()> {
    let (kind, header) = png_chunk(&mut chunks)?;
    if &kind != b"IHDR" || header.len() != 13 {
        return None;
    }
    let (width, height) = (be32(header, 0)?, be32(header, 4)?);
    if !(1..=IMAGE_PIXELS).contains(&width.checked_mul(height)?) {
        return None;
    }
    let (depth, color, interlace) = (header[8], header[9], header[12]);
    let channels = match (color, depth) {
        (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) => 1,
        (2, 8 | 16) => 3,
        (4, 8 | 16) => 2,
        (6, 8 | 16) => 4,
        _ => return None,
    };
    if header[10] != 0 || header[11] != 0 || interlace > 1 {
        return None;
    }

    let mut palette = 0;
    let mut transparency = false;
    let mut started_idat = false;
    let mut ended_idat = false;
    let mut idat = Vec::new();
    for _ in 1..4096 {
        let (kind, data) = png_chunk(&mut chunks)?;
        ended_idat |= started_idat && &kind != b"IDAT";
        match &kind {
            b"PLTE" if !started_idat && !transparency && palette == 0 => {
                palette = data.len() / 3;
                let max_entries = match color {
                    2 | 6 => 256,
                    3 => 1 << depth,
                    _ => return None,
                };
                if !data.len().is_multiple_of(3) || !(1..=max_entries).contains(&palette) {
                    return None;
                }
            }
            b"tRNS" if !started_idat && !transparency => {
                let valid = match color {
                    0 => data.len() == 2,
                    2 => data.len() == 6,
                    3 => (1..=palette).contains(&data.len()),
                    _ => false,
                };
                if !valid {
                    return None;
                }
                transparency = true;
            }
            b"IDAT" if !ended_idat && (color != 3 || palette != 0) => {
                started_idat = true;
                idat.extend_from_slice(data);
            }
            b"IEND" if started_idat && data.is_empty() && chunks.is_empty() => {
                return validate_png_rows(
                    &idat,
                    width as usize,
                    height as usize,
                    usize::from(depth) * channels,
                    interlace == 1,
                );
            }
            b"tRNS" => return None,
            _ if kind[0].is_ascii_lowercase() => (),
            _ => return None,
        }
    }
    None
}

fn png_chunk<'a>(chunks: &mut &'a [u8]) -> Option<([u8; 4], &'a [u8])> {
    let length = be32(chunks, 0)? as usize;
    let (chunk, remaining) = chunks.split_at_checked(length.checked_add(12)?)?;
    let end = chunk.len() - 4;
    let kind = read::<4>(chunk, 4)?;
    if !kind.iter().all(u8::is_ascii_alphabetic)
        || !kind[2].is_ascii_uppercase()
        || crc32fast::hash(&chunk[4..end]) != be32(chunk, end)?
    {
        return None;
    }
    *chunks = remaining;
    Some((kind, &chunk[8..end]))
}

fn validate_png_rows(
    idat: &[u8],
    width: usize,
    height: usize,
    bits_per_pixel: usize,
    interlaced: bool,
) -> Option<()> {
    use miniz_oxide::inflate::{
        TINFLStatus,
        core::{
            DecompressorOxide, decompress,
            inflate_flags::{
                TINFL_FLAG_PARSE_ZLIB_HEADER, TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
            },
        },
    };

    // Each pass lists its starting column and row, then its column and row strides.
    const ADAM7: [(usize, usize, usize, usize); 7] = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let passes: &[_] = if interlaced { &ADAM7 } else { &[(0, 0, 1, 1)] };
    let scanlines = passes.iter().filter_map(|&(x, y, dx, dy)| {
        let columns = width.saturating_sub(x).div_ceil(dx);
        let rows = height.saturating_sub(y).div_ceil(dy);
        (columns != 0 && rows != 0).then(|| ((columns * bits_per_pixel).div_ceil(8) + 1, rows))
    });
    // The pixel cap bounds each pass. Each pixel accounts for at most eight sample bytes
    // and one filter byte, so the sum fits even on 32-bit targets.
    let expected = scanlines.clone().map(|(stride, rows)| stride * rows).sum();
    let mut raw = vec![0; expected];
    let (status, _, written) = decompress(
        &mut DecompressorOxide::new(),
        idat,
        &mut raw,
        0,
        TINFL_FLAG_PARSE_ZLIB_HEADER | TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
    );
    if status != TINFLStatus::Done || written != expected {
        return None;
    }
    let mut rest = raw.as_slice();
    for (stride, rows) in scanlines {
        let (pass, remaining) = rest.split_at(stride * rows);
        if !pass.chunks_exact(stride).all(|row| row[0] <= 4) {
            return None;
        }
        rest = remaining;
    }
    Some(())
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

#[derive(Default)]
struct Track<'a> {
    handler: [u8; 4],
    width: u32,
    height: u32,
    descriptions: Option<&'a [u8]>,
    sizes: Option<&'a [u8]>,
    timing: Option<&'a [u8]>,
    chunks: Option<&'a [u8]>,
    offsets: Option<(&'a [u8], usize)>,
    local_references: Option<usize>,
}

struct BoxInfo {
    kind: [u8; 4],
    header: u64,
    length: u64,
}

impl BoxInfo {
    fn parse(bytes: &[u8], remaining: u64, top: bool) -> Option<Self> {
        let kind = read(bytes, 4)?;
        let size = u64::from(u32::from_be_bytes(read(bytes, 0)?));
        let (header, length) = match size {
            1 => (16, u64::from_be_bytes(read(bytes, 8)?)),
            0 if top => (8, remaining),
            n => (8, n),
        };
        (length >= header && length <= remaining).then_some(Self {
            kind,
            header,
            length,
        })
    }
}

#[derive(Default)]
struct Movie<'a> {
    duration: Option<(u64, u64)>,
    tracks: Vec<Track<'a>>,
    boxes: u32,
}

impl<'a> Movie<'a> {
    fn validate(bytes: &'a [u8], data: &[Range<u64>]) -> Result<(), MovieIssue> {
        use MovieIssue::Malformed;
        let mut movie = Self::default();
        movie.walk(bytes, b"moov", 0).ok_or(Malformed)?;
        let (duration, scale) = movie.duration.ok_or(Malformed)?;
        let mut video = false;
        if scale == 0 || duration == 0 || duration > 600 * scale {
            return Err(Malformed);
        }
        for track in &movie.tracks {
            let descriptions = track.validate_descriptions()?;
            let samples = track
                .validate_samples(data, descriptions)
                .ok_or(Malformed)?;
            match &track.handler {
                b"vide"
                    if (1..=8192).contains(&track.width)
                        && (1..=8192).contains(&track.height)
                        && track.width <= 8_294_400 / track.height
                        && samples <= 36_000 =>
                {
                    video = true;
                }
                b"soun" => (),
                _ => return Err(Malformed),
            }
        }
        video.then_some(()).ok_or(Malformed)
    }

    fn walk(&mut self, mut bytes: &'a [u8], parent: &[u8; 4], depth: u8) -> Option<()> {
        if depth > 8 {
            return None;
        }
        while !bytes.is_empty() {
            self.boxes += 1;
            if self.boxes > 100_000 {
                return None;
            }
            let info = BoxInfo::parse(bytes, bytes.len() as u64, false)?;
            let (part, rest) = bytes.split_at(info.length as usize);
            let part = &part[info.header as usize..];
            let word = |at| read(part, at).map(u32::from_be_bytes);
            match &info.kind {
                b"trak" if parent == b"moov" && self.tracks.len() < 8 => {
                    self.tracks.push(Track::default());
                    self.walk(part, &info.kind, depth + 1)?;
                }
                b"mdia" | b"edts" if parent == b"trak" => {
                    self.walk(part, &info.kind, depth + 1)?;
                }
                b"minf" if parent == b"mdia" => self.walk(part, &info.kind, depth + 1)?,
                b"dinf" | b"stbl" if parent == b"minf" => {
                    self.walk(part, &info.kind, depth + 1)?;
                }
                b"mvhd" if parent == b"moov" && self.duration.is_none() => {
                    self.duration = Some(match part.first()? {
                        0 => (u64::from(word(16)?), u64::from(word(12)?)),
                        1 => (u64::from_be_bytes(read(part, 24)?), u64::from(word(20)?)),
                        _ => return None,
                    });
                }
                b"tkhd" if parent == b"trak" => {
                    let offset = if *part.first()? == 1 { 88 } else { 76 };
                    let track = self.tracks.last_mut()?;
                    track.width = word(offset)? >> 16;
                    track.height = word(offset + 4)? >> 16;
                }
                b"hdlr" if parent == b"mdia" => self.tracks.last_mut()?.handler = read(part, 8)?,
                b"stsd" | b"stsz" | b"stts" | b"stsc" | b"stco" | b"co64" if parent == b"stbl" => {
                    self.tracks.last_mut()?.table(&info.kind, part)?;
                }
                b"dref" if parent == b"dinf" => {
                    let (entries, remainder) = part.get(8..)?.as_chunks::<12>();
                    let track = self.tracks.last_mut()?;
                    if track.local_references.is_some()
                        || !remainder.is_empty()
                        || entries.is_empty()
                        || entries.len() as u32 != word(4)?
                        || entries.iter().any(|entry| {
                            entry[..4] != 12_u32.to_be_bytes()
                                || !matches!(&entry[4..8], b"url " | b"alis")
                                || entry[8..12] != [0, 0, 0, 1]
                        })
                    {
                        return None;
                    }
                    track.local_references = Some(entries.len());
                }
                b"trak" | b"mvhd" | b"dref" | b"rmra" | b"rmda" | b"cmov" | b"moof" | b"mvex"
                | b"sidx" | b"mdat" => return None,
                _ => (),
            }
            bytes = rest;
        }
        Some(())
    }
}

impl<'a> Track<'a> {
    fn table(&mut self, kind: &[u8; 4], part: &'a [u8]) -> Option<()> {
        if part.get(..4)? != [0; 4] {
            return None;
        }
        let previous = match kind {
            b"stsd" => self.descriptions.replace(part),
            b"stsz" => self.sizes.replace(part),
            b"stts" => self.timing.replace(part),
            b"stsc" => self.chunks.replace(part),
            b"stco" => self.offsets.replace((part, 4)).map(|(part, _)| part),
            b"co64" => self.offsets.replace((part, 8)).map(|(part, _)| part),
            _ => return None,
        };
        previous.is_none().then_some(())
    }

    fn validate_samples(&self, data: &[Range<u64>], descriptions: u32) -> Option<u32> {
        let sizes = self.sizes?;
        let fixed_size = be32(sizes, 4)?;
        let count = be32(sizes, 8)?;
        let sizes = sizes.get(12..)?;
        let expected = if fixed_size == 0 {
            (count as usize).checked_mul(4)?
        } else {
            0
        };
        // Bound even default-size audio tables by the source length budget.
        if count == 0 || count > 500 * 1024 * 1024 || sizes.len() != expected {
            return None;
        }
        let timing = table_rows(self.timing?, 8)?;
        let timed = timing.chunks_exact(8).try_fold(0u32, |sum, row| {
            let run = be32(row, 0)?;
            let delta = be32(row, 4)?;
            if run == 0 || delta == 0 {
                return None;
            }
            sum.checked_add(run)
        })?;
        if timed != count {
            return None;
        }

        let (offsets, width) = self.offsets?;
        let offsets = table_rows(offsets, width)?;
        let chunks = table_rows(self.chunks?, 12)?;
        let mut maps = chunks.chunks_exact(12).peekable();
        let mut consumed = 0u32;
        let mut samples_per_chunk = 0u32;
        let mut last_end = 0;
        for (index, offset) in offsets.chunks_exact(width).enumerate() {
            let number = index as u32 + 1;
            if let Some(row) = maps.peek()
                && be32(row, 0)? == number
            {
                samples_per_chunk = be32(row, 4)?;
                if !(1..=descriptions).contains(&be32(row, 8)?) {
                    return None;
                }
                maps.next();
            }
            let next = consumed.checked_add(samples_per_chunk)?;
            if samples_per_chunk == 0 || next > count {
                return None;
            }
            let length = if fixed_size != 0 {
                u64::from(fixed_size) * u64::from(samples_per_chunk)
            } else {
                sizes[(consumed as usize) * 4..(next as usize) * 4]
                    .chunks_exact(4)
                    .try_fold(0u64, |sum, row| {
                        let size = be32(row, 0)?;
                        (size > 0).then_some(sum + u64::from(size))
                    })?
            };
            let start = if width == 4 {
                u64::from(be32(offset, 0)?)
            } else {
                u64::from_be_bytes(read(offset, 0)?)
            };
            let end = start.checked_add(length)?;
            let region = data.get(
                data.partition_point(|range| range.start <= start)
                    .checked_sub(1)?,
            )?;
            if start < last_end || end > region.end {
                return None;
            }
            last_end = end;
            consumed = next;
        }
        (consumed == count && maps.next().is_none()).then_some(count)
    }

    fn validate_descriptions(&self) -> Result<u32, MovieIssue> {
        use MovieIssue::{Malformed, UnsupportedCodec};
        let descriptions = self.descriptions.ok_or(Malformed)?;
        let mut entries = descriptions.get(8..).ok_or(Malformed)?;
        let count = be32(descriptions, 4).ok_or(Malformed)?;
        if !(1..=32).contains(&count) {
            return Err(Malformed);
        }
        let local = self.local_references.ok_or(Malformed)?;
        for _ in 0..count {
            let info = BoxInfo::parse(entries, entries.len() as u64, false).ok_or(Malformed)?;
            let (entry, rest) = entries.split_at(info.length as usize);
            let entry = &entry[info.header as usize..];
            let reference = u16::from_be_bytes(read(entry, 6).ok_or(Malformed)?) as usize;
            if entry.get(..6) != Some(&[0; 6]) || !(1..=local).contains(&reference) {
                return Err(Malformed);
            }
            match (&self.handler, &info.kind) {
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
                (b"soun", b"mp4a") => {
                    let children = match u16::from_be_bytes(read(entry, 8).ok_or(Malformed)?) {
                        0 => entry.get(28..),
                        1 => entry.get(44..),
                        _ => None,
                    }
                    .ok_or(Malformed)?;
                    let config = codec_box(children, b"esds")
                        .or_else(|| codec_box(codec_box(children, b"wave")?, b"esds"))
                        .ok_or(Malformed)?;
                    aac(config).ok_or(Malformed)?;
                }
                (b"vide" | b"soun", _) => return Err(UnsupportedCodec),
                _ => return Err(Malformed),
            }
            if &self.handler == b"vide" {
                let width = u32::from(u16::from_be_bytes(read(entry, 24).ok_or(Malformed)?));
                let height = u32::from(u16::from_be_bytes(read(entry, 26).ok_or(Malformed)?));
                if !(1..=8192).contains(&width)
                    || !(1..=8192).contains(&height)
                    || width > 8_294_400 / height
                {
                    return Err(Malformed);
                }
            }
            entries = rest;
        }
        entries.is_empty().then_some(count).ok_or(Malformed)
    }
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    read(bytes, at).map(u32::from_be_bytes)
}

fn table_rows(bytes: &[u8], width: usize) -> Option<&[u8]> {
    let rows = bytes.get(8..)?;
    (rows.len() == (be32(bytes, 4)? as usize).checked_mul(width)?).then_some(rows)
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
        for _ in 0..count {
            let unit = nal(&mut bytes)?;
            if unit.len() < 2 || unit[0] & 0xfe != kind << 1 || unit[1] & 7 == 0 {
                return None;
            }
            if matches!(kind, 32..=34) {
                parameter_sets |= 1 << (kind - 32);
            }
        }
    }
    (bytes.is_empty() && parameter_sets == 0b111).then_some(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_validation_does_not_parse_png_metadata_payloads() {
        const COLOR_AND_TEXT: &[u8] =
            include_bytes!("../../../checklist-difftest/fixtures/3Gb/selected-color-text.png");
        const COMPRESSED_TEXT: &[u8] =
            include_bytes!("../../../checklist-difftest/fixtures/3Gb/selected-compressed-text.png");
        const OPAQUE_TEXT: &[u8] =
            include_bytes!("../../../checklist-difftest/fixtures/3Gb/selected-opaque-text.png");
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
        let original =
            include_bytes!("../../../checklist-difftest/fixtures/3Gb/selected-large.png");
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
        let original =
            include_bytes!("../../../checklist-difftest/fixtures/3Gb/selected-check.jpg");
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
        const FILE: &[u8] =
            include_bytes!("../../../checklist-difftest/fixtures/3Gb/selected-avc.mp4");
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
            include_bytes!("../../../checklist-difftest/fixtures/3Gb/selected-hevc-aac.mp4");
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
}
