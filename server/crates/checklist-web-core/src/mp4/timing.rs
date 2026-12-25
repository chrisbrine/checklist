use super::boxes::{Atom, Boxes, Reader};
use super::{Error, Result, Sample};

pub(super) fn apply(
    media: &Boxes,
    track: &Boxes,
    table: &Boxes,
    samples: &mut [Sample],
) -> Result<(u32, i64)> {
    let (scale, duration) = media_header(media.one(b"mdhd")?)?;
    let edit = edit_offset(track)?;
    read_runs(table, samples)?;
    let elapsed = timeline(samples, edit, scale)?;
    if duration != 0 && duration != elapsed as u64 {
        return Err(Error::InvalidTiming);
    }
    Ok((scale, micros(elapsed, scale)?))
}

fn media_header(atom: Atom) -> Result<(u32, u64)> {
    let mut input = Reader(atom.data);
    let wide = input.version(1)? == 1;
    input.take(if wide { 16 } else { 8 })?;
    let scale = input.word()?;
    let duration = if wide {
        input.long()?
    } else {
        input.word()?.into()
    };
    input.take(4)?; // language and predefined
    if scale == 0 {
        return Err(Error::InvalidTiming);
    }
    Ok((scale, duration))
}

/// A single normal-speed edit is how MP4 muxers compensate for B-frame
/// composition delay. Multiple edits or gaps need a different playback model.
fn edit_offset(track: &Boxes) -> Result<i64> {
    let Some(edits) = track.optional(b"edts")? else {
        return Ok(0);
    };
    let list = edits.children(0)?.one(b"elst")?;
    single_edit(Reader(list.data))
}

fn single_edit(mut input: Reader) -> Result<i64> {
    let wide = input.version(1)? == 1;
    if input.word()? != 1 {
        return Err(Error::UnsupportedEdit);
    }
    let time = media_time(&mut input, wide)?;
    if time < 0 || input.word()? != 0x10000 {
        return Err(Error::UnsupportedEdit);
    }
    input.finish()?;
    Ok(time)
}

/// Keep durations and composition deltas in track ticks until the final pass.
/// Version 0 ctts is unsigned, version 1 allows negative deltas.
fn runs(atom: Atom, mut samples: &mut [Sample], composition: bool) -> Result<()> {
    let mut input = Reader(atom.data);
    let version = input.version(u8::from(composition))?;
    for _ in 0..input.count()? {
        let (length, value) = time_run(&mut input, version, composition)?;
        let (run, rest) = samples
            .split_at_mut_checked(length)
            .ok_or(Error::InvalidTable)?;
        samples = rest;
        if composition {
            run.iter_mut().for_each(|sample| sample.pts_us = value);
        } else {
            run.iter_mut().for_each(|sample| sample.duration_us = value);
        }
    }
    input.finish()?;
    samples.is_empty().then_some(()).ok_or(Error::InvalidTable)
}

fn micros(ticks: i64, timescale: u32) -> Result<i64> {
    // Round once, symmetrically for negative DTS. Limit the result to numbers
    // that survive JSON -> JS -> WebCodecs without losing integer precision.
    let numerator = i128::from(ticks) * 1_000_000;
    let scale = i128::from(timescale);
    let rounded = (numerator + numerator.signum() * (scale / 2)) / scale;
    if rounded.abs() > (1_i128 << 53) - 1 {
        return Err(Error::Overflow);
    }
    Ok(rounded as i64)
}

fn timeline(samples: &mut [Sample], edit: i64, scale: u32) -> Result<i64> {
    let mut elapsed = 0_i64;
    for sample in samples {
        let decode = elapsed.checked_sub(edit).ok_or(Error::Overflow)?;
        let presentation = decode.checked_add(sample.pts_us).ok_or(Error::Overflow)?;
        elapsed = elapsed
            .checked_add(sample.duration_us)
            .ok_or(Error::Overflow)?;
        sample.dts_us = micros(decode, scale)?;
        sample.pts_us = micros(presentation, scale)?;
        sample.duration_us = micros(sample.duration_us, scale)?;
        if sample.duration_us == 0 {
            return Err(Error::InvalidTiming);
        }
    }
    Ok(elapsed)
}

fn time_run(input: &mut Reader, version: u8, composition: bool) -> Result<(usize, i64)> {
    let length = input.count()?;
    let value = if version == 1 {
        i64::from(i32::from_be_bytes(input.array()?))
    } else {
        i64::from(input.word()?)
    };
    if length == 0 || (!composition && value == 0) {
        return Err(Error::InvalidTiming);
    }
    Ok((length, value))
}

fn read_runs(table: &Boxes, samples: &mut [Sample]) -> Result<()> {
    runs(table.one(b"stts")?, samples, false)?;
    if let Some(ctts) = table.optional(b"ctts")? {
        runs(ctts, samples, true)?;
    }
    Ok(())
}

fn media_time(input: &mut Reader, wide: bool) -> Result<i64> {
    input.take(if wide { 8 } else { 4 })?;
    let time = if wide {
        i64::from_be_bytes(input.array()?)
    } else {
        i32::from_be_bytes(input.array()?).into()
    };
    Ok(time)
}
