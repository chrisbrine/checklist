use super::{HEADER_LIMIT, MovieIssue, Source, be32, read};
use std::ops::Range;

mod codecs;

const METADATA_LIMIT: u64 = 4 * 1024 * 1024;

impl Source<'_> {
    pub async fn movie(&self) -> Option<Result<(), MovieIssue>> {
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
            if offset == 0
                && (&info.kind != b"ftyp" || length < 8 || !valid_brand(&self.read(body, 4).await?))
            {
                return None;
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

fn valid_brand(brand: &[u8]) -> bool {
    matches!(
        brand,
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
    )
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
            self.visit(&info.kind, parent, &part[info.header as usize..], depth)?;
            bytes = rest;
        }
        Some(())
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
            (b"mdia", b"hdlr") => self.tracks.last_mut()?.handler = read(part, 8)?,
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

    fn dimensions(&mut self, part: &[u8]) -> Option<()> {
        let offset = if *part.first()? == 1 { 88 } else { 76 };
        self.width = be32(part, offset)? >> 16;
        self.height = be32(part, offset + 4)? >> 16;
        Some(())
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

    fn validate_chunks(
        &self,
        data: &[Range<u64>],
        descriptions: u32,
        samples: &Samples<'_>,
    ) -> Option<()> {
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
                samples_per_chunk = mapped_samples(row, descriptions)?;
                maps.next();
            }
            let next = consumed.checked_add(samples_per_chunk)?;
            if samples_per_chunk == 0 || next > samples.count {
                return None;
            }
            let length = samples.byte_length(consumed..next)?;
            let start = chunk_offset(offset, width)?;
            last_end = chunk_end(start, length, last_end, data)?;
            consumed = next;
        }
        (consumed == samples.count && maps.next().is_none()).then_some(())
    }

    fn validate_descriptions(&self) -> Result<u32, MovieIssue> {
        use MovieIssue::Malformed;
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
            codecs::validate(&self.handler, &info.kind, entry)?;
            entries = rest;
        }
        entries.is_empty().then_some(count).ok_or(Malformed)
    }
}

struct Samples<'a> {
    count: u32,
    fixed_size: u32,
    sizes: &'a [u8],
}

impl<'a> Samples<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let fixed_size = be32(bytes, 4)?;
        let count = be32(bytes, 8)?;
        let sizes = bytes.get(12..)?;
        let expected = if fixed_size == 0 {
            (count as usize).checked_mul(4)?
        } else {
            0
        };
        // Bound even default-size audio tables by the source length budget.
        if count == 0 || count > 500 * 1024 * 1024 || sizes.len() != expected {
            return None;
        }
        Some(Self {
            count,
            fixed_size,
            sizes,
        })
    }

    fn byte_length(&self, range: Range<u32>) -> Option<u64> {
        if self.fixed_size != 0 {
            return Some(u64::from(self.fixed_size) * u64::from(range.end - range.start));
        }
        self.sizes[(range.start as usize) * 4..(range.end as usize) * 4]
            .chunks_exact(4)
            .try_fold(0u64, |sum, row| {
                let size = be32(row, 0)?;
                (size > 0).then_some(sum + u64::from(size))
            })
    }
}

fn timed_samples(bytes: &[u8]) -> Option<u32> {
    table_rows(bytes, 8)?
        .chunks_exact(8)
        .try_fold(0u32, |sum, row| {
            let run = be32(row, 0)?;
            let delta = be32(row, 4)?;
            if run == 0 || delta == 0 {
                return None;
            }
            sum.checked_add(run)
        })
}

fn mapped_samples(row: &[u8], descriptions: u32) -> Option<u32> {
    let samples = be32(row, 4)?;
    (1..=descriptions)
        .contains(&be32(row, 8)?)
        .then_some(samples)
}

fn chunk_offset(offset: &[u8], width: usize) -> Option<u64> {
    if width == 4 {
        be32(offset, 0).map(u64::from)
    } else {
        read(offset, 0).map(u64::from_be_bytes)
    }
}

fn chunk_end(start: u64, length: u64, last_end: u64, data: &[Range<u64>]) -> Option<u64> {
    let end = start.checked_add(length)?;
    let region = data.get(
        data.partition_point(|range| range.start <= start)
            .checked_sub(1)?,
    )?;
    (start >= last_end && end <= region.end).then_some(end)
}

fn table_rows(bytes: &[u8], width: usize) -> Option<&[u8]> {
    let rows = bytes.get(8..)?;
    (rows.len() == (be32(bytes, 4)? as usize).checked_mul(width)?).then_some(rows)
}
