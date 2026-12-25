//! Track display and edit metadata. Fall back before decoding if the canvas
//! would need to transform pixels, hide samples or synthesize an empty edit.
use super::boxes::{Boxes, Reader};
use super::{Error, Result};

pub(super) fn require_identity(track: &Boxes) -> Result<()> {
    let mut input = Reader(track.one(b"tkhd")?.data);
    // Unlike sample tables, tkhd carries track enablement flags. Version 1
    // widens creation, modification and duration by four bytes each.
    let skip = match input.byte()? {
        0 => 39,
        1 => 51,
        _ => return Err(Error::UnsupportedVersion),
    };
    input.take(skip)?;
    // The first two columns use 16.16 fixed point, the third uses 2.30.
    for expected in [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30] {
        if input.word()? != expected {
            return Err(Error::UnsupportedTransform);
        }
    }
    input.take(8)?; // display width and height
    Ok(())
}

pub(super) struct Edit {
    pub(super) start: i64,
    duration: u64,
    movie_scale: u32,
}

impl Edit {
    // The segment is in movie ticks, the presented span in media ticks.
    // Accept only the whole span rounded up to a movie tick. Comparing in
    // ticks avoids concealing a small trim when converting to microseconds.
    pub(super) fn validate(&self, first: i64, end: i64, scale: u32) -> Result<()> {
        if first != 0 || end <= 0 {
            return Err(Error::UnsupportedEdit);
        }
        let duration = (u128::from(self.movie_scale) * end as u128).div_ceil(u128::from(scale));
        if duration != u128::from(self.duration) {
            return Err(Error::UnsupportedEdit);
        }
        Ok(())
    }
}

pub(super) fn edit(movie: &Boxes, track: &Boxes) -> Result<Option<Edit>> {
    let Some(edits) = track.optional(b"edts")? else {
        return Ok(None);
    };
    let list = edits.children(0)?.one(b"elst")?;
    let (duration, start) = single_edit(Reader(list.data))?;
    let mut header = Reader(movie.one(b"mvhd")?.data);
    let movie_scale = timescale(&mut header)?.0;
    Ok(Some(Edit {
        duration,
        start,
        movie_scale,
    }))
}

pub(super) fn timescale(input: &mut Reader) -> Result<(u32, bool)> {
    let wide = input.version(1)? == 1;
    input.take(if wide { 16 } else { 8 })?;
    let scale = input.word()?;
    if scale == 0 {
        return Err(Error::InvalidTiming);
    }
    Ok((scale, wide))
}

fn single_edit(mut input: Reader) -> Result<(u64, i64)> {
    let version = input.version(1)?;
    if input.word()? != 1 {
        return Err(Error::UnsupportedEdit);
    }
    let (duration, start) = segment(&mut input, version)?;
    if start < 0 || input.word()? != 0x10000 {
        return Err(Error::UnsupportedEdit);
    }
    input.finish()?;
    Ok((duration, start))
}

fn segment(input: &mut Reader, version: u8) -> Result<(u64, i64)> {
    Ok(if version == 1 {
        (input.long()?, i64::from_be_bytes(input.array()?))
    } else {
        (
            u64::from(input.word()?),
            i64::from(i32::from_be_bytes(input.array()?)),
        )
    })
}
