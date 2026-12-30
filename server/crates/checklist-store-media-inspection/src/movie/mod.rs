use super::{HEADER_LIMIT, MovieIssue, Source, Window, be32, read};
use std::ops::Range;

mod codecs;
mod samples;

use samples::{Samples, chunk_end, chunk_offset, mapped_samples, table_rows, timed_samples};

const METADATA_LIMIT: u64 = 4 * 1024 * 1024;

/// Bounded `moov` payload and `mdat` ranges fetched asynchronously so CPU-heavy
/// ISO BMFF box/sample validation can run on a blocking worker thread.
pub struct FetchedMovie {
    moov: Vec<u8>,
    data: Vec<Range<u64>>,
}

impl FetchedMovie {
    pub fn validate(&self) -> Result<(), MovieIssue> {
        Movie::validate(&self.moov, &self.data)
    }
}

impl Source<'_> {
    pub async fn fetch_movie(&self, beginning: &[u8]) -> Option<FetchedMovie> {
        fetch_movie_boxes(self, beginning).await
    }
}

async fn fetch_movie_boxes(source: &Source<'_>, beginning: &[u8]) -> Option<FetchedMovie> {
    let mut window = Window::new(source, beginning);
    let (mut offset, mut movie, mut data) = (0, None, Vec::new());
    for _ in 0..HEADER_LIMIT {
        if offset == source.size {
            return Some(FetchedMovie { moov: movie?, data });
        }
        offset = read_top_box(&mut window, source.size, offset, &mut movie, &mut data).await?;
    }
    None
}

async fn read_top_box(window: &mut Window<'_>, total: u64, offset: u64, movie: &mut Option<Vec<u8>>, data: &mut Vec<Range<u64>>) -> Option<u64> {
    let header = window.read(offset, (total - offset).min(16)).await?;
    let info = BoxInfo::parse(&header, total - offset, true)?;
    let (body, length) = (offset.checked_add(info.header)?, info.length - info.header);
    if offset == 0 && !(&info.kind == b"ftyp" && length >= 8 && valid_brand(&window.read(body, 4).await?)) { return None; }
    classify_top_box(window, &info.kind, body, length, movie, data).await?;
    offset.checked_add(info.length)
}

async fn classify_top_box(window: &mut Window<'_>, kind: &[u8; 4], body: u64, length: u64, movie: &mut Option<Vec<u8>>, data: &mut Vec<Range<u64>>) -> Option<()> {
    match kind {
        b"moov" if movie.is_none() && length <= METADATA_LIMIT => *movie = Some(window.read(body, length).await?),
        b"moov" | b"rmra" | b"rmda" | b"cmov" | b"moof" | b"mvex" | b"sidx" => return None,
        b"mdat" if length != 0 => data.push(body..body.checked_add(length)?),
        _ => (),
    }
    Some(())
}

fn valid_brand(brand: &[u8]) -> bool {
    matches!(brand, b"isom" | b"iso2" | b"iso4" | b"iso5" | b"iso6" | b"mp41" | b"mp42" | b"avc1" | b"M4V " | b"M4VH" | b"M4VP" | b"qt  ")
}

#[derive(Default)]
struct Track<'a> {
    handler: Option<[u8; 4]>,
    dimensions: Option<(u32, u32)>,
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
pub(super) struct Movie<'a> {
    duration: Option<(u64, u64)>,
    tracks: Vec<Track<'a>>,
    boxes: u32,
}

impl<'a> Movie<'a> {
    pub(super) fn validate(bytes: &'a [u8], data: &[Range<u64>]) -> Result<(), MovieIssue> {
        use MovieIssue::Malformed;
        let mut movie = Self::default();
        movie.walk(bytes, b"moov", 0).ok_or(Malformed)?;
        let (duration, scale) = movie.duration.ok_or(Malformed)?;
        let mut video = false;
        if scale == 0 || duration == 0 || duration > 600 * scale {
            return Err(Malformed);
        }
        for track in &movie.tracks {
            video |= validate_track(track, data)?;
        }
        video.then_some(()).ok_or(Malformed)
    }

    fn walk(&mut self, bytes: &'a [u8], parent: &[u8; 4], depth: u8) -> Option<()> {
        walk_movie_boxes(self, bytes, parent, depth)
    }

    fn visit(&mut self, kind: &[u8; 4], parent: &[u8; 4], part: &'a [u8], depth: u8) -> Option<()> {
        match (parent, kind) {
            (b"moov", b"trak") if self.tracks.len() < 8 => {
                self.tracks.push(Track::default());
                self.walk(part, kind, depth + 1)?;
            }
            (b"trak", b"mdia" | b"edts") | (b"mdia", b"minf") | (b"minf", b"dinf" | b"stbl") => {
                self.walk(part, kind, depth + 1)?;
            }
            (b"moov", b"mvhd") if self.duration.is_none() => {
                self.duration = Some(movie_duration(part)?);
            }
            (b"trak", b"tkhd") => self.tracks.last_mut()?.dimensions(part)?,
            (b"mdia", b"hdlr") => self.tracks.last_mut()?.set_handler(part)?,
            (b"stbl", b"stsd" | b"stsz" | b"stts" | b"stsc" | b"stco" | b"co64") => {
                self.tracks.last_mut()?.table(kind, part)?;
            }
            (b"dinf", b"dref") => self.tracks.last_mut()?.local_references(part)?,
            (
                _,
                b"trak" | b"mvhd" | b"dref" | b"rmra" | b"rmda" | b"cmov" | b"moof" | b"mvex"
                | b"sidx" | b"mdat",
            ) => return None,
            _ => (),
        }
        Some(())
    }
}

fn movie_duration(bytes: &[u8]) -> Option<(u64, u64)> {
    match bytes.first()? {
        0 => Some((u64::from(be32(bytes, 16)?), u64::from(be32(bytes, 12)?))),
        1 => Some((
            u64::from_be_bytes(read(bytes, 24)?),
            u64::from(be32(bytes, 20)?),
        )),
        _ => None,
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

    fn set_handler(&mut self, part: &[u8]) -> Option<()> {
        let handler = read(part, 8)?;
        self.handler.replace(handler).is_none().then_some(())
    }

    fn dimensions(&mut self, part: &[u8]) -> Option<()> {
        let offset = match *part.first()? {
            0 => 76,
            1 => 88,
            _ => return None,
        };
        let width = be32(part, offset)? >> 16;
        let height = be32(part, offset + 4)? >> 16;
        self.dimensions
            .replace((width, height))
            .is_none()
            .then_some(())
    }

    fn local_references(&mut self, part: &[u8]) -> Option<()> {
        let (entries, remainder) = part.get(8..)?.as_chunks::<12>();
        if self.local_references.is_some()
            || !remainder.is_empty()
            || entries.is_empty()
            || entries.len() as u32 != be32(part, 4)?
            || entries.iter().any(|entry| {
                entry[..4] != 12_u32.to_be_bytes()
                    || !matches!(&entry[4..8], b"url " | b"alis")
                    || entry[8..12] != [0, 0, 0, 1]
            })
        {
            return None;
        }
        self.local_references = Some(entries.len());
        Some(())
    }

    fn validate_samples(&self, data: &[Range<u64>], descriptions: u32) -> Option<u32> {
        let samples = Samples::parse(self.sizes?)?;
        if timed_samples(self.timing?)? != samples.count {
            return None;
        }
        self.validate_chunks(data, descriptions, &samples)?;
        Some(samples.count)
    }

    fn validate_chunks(&self, data: &[Range<u64>], descriptions: u32, samples: &Samples<'_>) -> Option<()> {
        validate_track_chunks(self, data, descriptions, samples)
    }

    fn validate_descriptions(&self, handler: &[u8; 4]) -> Result<u32, MovieIssue> { validate_track_descriptions(self, handler) }
}

fn walk_movie_boxes<'a>(movie: &mut Movie<'a>, mut bytes: &'a [u8], parent: &[u8; 4], depth: u8) -> Option<()> {
    if depth > 8 { return None; }
    while !bytes.is_empty() {
        movie.boxes += 1;
        if movie.boxes > 100_000 { return None; }
        let info = BoxInfo::parse(bytes, bytes.len() as u64, false)?;
        let (part, rest) = bytes.split_at(info.length as usize);
        movie.visit(&info.kind, parent, &part[info.header as usize..], depth)?;
        bytes = rest;
    }
    Some(())
}

fn advance_chunk_span(
    (consumed, samples_per_chunk, last_end): (&mut u32, u32, &mut u64),
    (offset, width): (&[u8], usize),
    samples: &Samples<'_>,
    data: &[Range<u64>],
) -> Option<()> {
    let next = consumed.checked_add(samples_per_chunk)?;
    if samples_per_chunk == 0 || next > samples.count { return None; }
    let length = samples.byte_length(*consumed..next)?;
    *last_end = chunk_end(chunk_offset(offset, width)?, length, *last_end, data)?;
    *consumed = next;
    Some(())
}

fn validate_track_chunks(
    track: &Track<'_>, data: &[Range<u64>], descriptions: u32, samples: &Samples<'_>,
) -> Option<()> {
    let (offsets, width) = track.offsets?;
    let (offsets, chunks) = (table_rows(offsets, width)?, table_rows(track.chunks?, 12)?);
    let mut maps = chunks.chunks_exact(12).peekable();
    let (mut consumed, mut samples_per_chunk, mut last_end) = (0u32, 0u32, 0u64);
    for (index, offset) in offsets.chunks_exact(width).enumerate() {
        let number = index as u32 + 1;
        if let Some(row) = maps.peek() && be32(row, 0)? == number {
            samples_per_chunk = mapped_samples(row, descriptions)?;
            maps.next();
        }
        advance_chunk_span((&mut consumed, samples_per_chunk, &mut last_end), (offset, width), samples, data)?;
    }
    (consumed == samples.count && maps.next().is_none()).then_some(())
}

fn validate_track_descriptions(track: &Track<'_>, handler: &[u8; 4]) -> Result<u32, MovieIssue> {
    use MovieIssue::Malformed;
    let descriptions = track.descriptions.ok_or(Malformed)?;
    let mut entries = descriptions.get(8..).ok_or(Malformed)?;
    let count = be32(descriptions, 4).ok_or(Malformed)?;
    if !(1..=32).contains(&count) {
        return Err(Malformed);
    }
    let local = track.local_references.ok_or(Malformed)?;
    for _ in 0..count {
        let info = BoxInfo::parse(entries, entries.len() as u64, false).ok_or(Malformed)?;
        let (entry, rest) = entries.split_at(info.length as usize);
        let entry = &entry[info.header as usize..];
        let reference = u16::from_be_bytes(read(entry, 6).ok_or(Malformed)?) as usize;
        if entry.get(..6) != Some(&[0; 6]) || !(1..=local).contains(&reference) {
            return Err(Malformed);
        }
        codecs::validate(handler, &info.kind, entry)?;
        entries = rest;
    }
    entries.is_empty().then_some(count).ok_or(Malformed)
}

fn validate_track(track: &Track<'_>, data: &[Range<u64>]) -> Result<bool, MovieIssue> {
    use MovieIssue::Malformed;
    let handler = track.handler.ok_or(Malformed)?;
    let (width, height) = track.dimensions.ok_or(Malformed)?;
    let descriptions = track.validate_descriptions(&handler)?;
    let samples = track
        .validate_samples(data, descriptions)
        .ok_or(Malformed)?;
    match &handler {
        b"vide"
            if (1..=8192).contains(&width)
                && (1..=8192).contains(&height)
                && width <= 8_294_400 / height
                && samples <= 36_000 =>
        {
            Ok(true)
        }
        b"soun" => Ok(false),
        _ => Err(Malformed),
    }
}
