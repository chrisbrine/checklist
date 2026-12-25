//! Bounded demux for non-fragmented, single-description AVC video. Timestamps
//! are in microseconds on the movie timeline, including the track's edit.
mod boxes;
mod chunks;
mod timing;
mod track;

#[cfg(test)]
mod tests;

use boxes::{Atom, Boxes, Reader};
use serde::Serialize;

const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_SAMPLES: usize = 65_536;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    FileLimit,
    BoxLimit,
    SampleLimit,
    InvalidBox,
    DuplicateBox,
    MissingBox,
    Truncated,
    Overflow,
    UnsupportedVersion,
    UnsupportedCodec,
    UnsupportedEdit,
    UnsupportedTransform,
    Fragmented,
    InvalidConfig,
    InvalidTable,
    InvalidTiming,
    OutsideMedia,
    Overlap,
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Serialize)]
pub struct Clip {
    pub codec: String,
    pub description: Vec<u8>,
    pub width: u16,
    pub height: u16,
    pub timescale: u32,
    pub duration_us: i64,
    /// Compressed samples in decode order, even when PTS is non-monotonic.
    pub samples: Vec<Sample>,
}

#[derive(Debug, Default, Serialize)]
pub struct Sample {
    pub offset: usize,
    pub size: usize,
    pub dts_us: i64,
    pub pts_us: i64,
    pub duration_us: i64,
    pub is_keyframe: bool,
}

/// Parse an in-memory MP4 without copying any compressed sample bytes.
/// Limits are 64 MiB, 65,536 samples, 4,096 siblings and eight levels.
pub fn parse(bytes: &[u8]) -> Result<Clip> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::FileLimit);
    }
    let root = Atom::root(bytes).children(0)?;
    let movie = movie_boxes(&root)?;
    for track in movie.all(*b"trak") {
        let track = track.children(0)?;
        let media = track.one(b"mdia")?.children(0)?;
        if is_video(&media)? {
            track::require_identity(&track)?;
            let edit = track::edit(&movie, &track)?;
            return video(&root, &media, edit);
        }
    }
    Err(Error::UnsupportedCodec)
}

fn video(root: &Boxes, media: &Boxes, edit: Option<track::Edit>) -> Result<Clip> {
    let table = sample_table(media)?;
    let entry = sample_entry(table.one(b"stsd")?)?;
    let (width, height) = dimensions(entry)?;
    let avcc = entry.children(78)?.one(b"avcC")?.data;
    let codec = configuration(entry.kind, avcc)?;
    let mut samples = chunks::samples(&table, root)?;
    let (timescale, duration_us) = timing::apply(media, edit, &table, &mut samples)?;
    Ok(Clip {
        codec,
        description: avcc.to_vec(),
        width,
        height,
        timescale,
        duration_us,
        samples,
    })
}

fn sample_table<'a>(media: &Boxes<'a>) -> Result<Boxes<'a>> {
    let media_info = media.one(b"minf")?.children(0)?;
    media_info.one(b"stbl")?.children(0)
}

fn sample_entry(stsd: Atom<'_>) -> Result<Atom<'_>> {
    let mut description = Reader(stsd.data);
    description.version(0)?;
    if description.word()? != 1 {
        return Err(Error::InvalidTable);
    }
    let entry = stsd.children(8)?.single()?;
    if !matches!(&entry.kind, b"avc1" | b"avc3") {
        return Err(Error::UnsupportedCodec);
    }
    Ok(entry)
}

fn configuration(kind: [u8; 4], data: &[u8]) -> Result<String> {
    if data.len() > 65_535 {
        return Err(Error::InvalidConfig);
    }
    let mut reader = Reader(data);
    let [version, profile, flags, level, length, sps] = reader.array()?;
    if version != 1 || length & 3 == 2 || length & 0xfc != 0xfc || sps & 0xe0 != 0xe0 {
        return Err(Error::InvalidConfig);
    }
    let prefix = if &kind == b"avc1" { "avc1" } else { "avc3" };
    validate_sets(reader, sps & 31, prefix == "avc1")?;
    Ok(format!("{prefix}.{profile:02X}{flags:02X}{level:02X}"))
}

fn parameter_sets(reader: &mut Reader, count: u8) -> Result<()> {
    for _ in 0..count {
        let size = reader.short()?;
        if size == 0 {
            return Err(Error::InvalidConfig);
        }
        reader.take(size.into())?;
    }
    Ok(())
}

fn movie_boxes<'a>(root: &Boxes<'a>) -> Result<Boxes<'a>> {
    let brand = root.one(b"ftyp")?.data;
    if brand.len() < 8 || !brand.len().is_multiple_of(4) {
        return Err(Error::InvalidBox);
    }
    let movie = root.one(b"moov")?.children(0)?;
    if root.all(*b"moof").next().is_some() || movie.optional(b"mvex")?.is_some() {
        return Err(Error::Fragmented);
    }
    Ok(movie)
}

fn is_video(media: &Boxes) -> Result<bool> {
    let mut handler = Reader(media.one(b"hdlr")?.data);
    handler.version(0)?;
    handler.take(4)?;
    Ok(handler.take(4)? == b"vide")
}

fn dimensions(entry: Atom) -> Result<(u16, u16)> {
    let mut visual = Reader(entry.data);
    visual.take(24)?;
    let (width, height) = (visual.short()?, visual.short()?);
    if width == 0 || height == 0 {
        return Err(Error::InvalidConfig);
    }
    Ok((width, height))
}

fn validate_sets(mut reader: Reader, sequence_count: u8, required: bool) -> Result<()> {
    parameter_sets(&mut reader, sequence_count)?;
    let picture_count = reader.byte()?;
    parameter_sets(&mut reader, picture_count)?;
    if required && (sequence_count == 0 || picture_count == 0) {
        return Err(Error::InvalidConfig);
    }
    // High-profile records may include chroma, bit depth and extended SPS.
    if !reader.0.is_empty() {
        reader.take(3)?;
        let extended = reader.byte()?;
        parameter_sets(&mut reader, extended)?;
        reader.finish()?;
    }
    Ok(())
}
