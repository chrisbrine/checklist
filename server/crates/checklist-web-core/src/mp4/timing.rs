use super::boxes::{Atom, Boxes, Reader};
use super::{Error, Result, Sample, track};

pub(super) fn apply(
    media: &Boxes,
    edit: Option<track::Edit>,
    table: &Boxes,
    samples: &mut [Sample],
) -> Result<(u32, i64)> {
    let (scale, duration) = media_header(media.one(b"mdhd")?)?;
    read_runs(table, samples)?;
    let offset = edit.as_ref().map_or(0, |e| e.start);
    let span = timeline(samples, offset, scale)?;
    let length = span.length(edit, scale, duration)?;
    Ok((scale, micros(length, scale)?))
}

fn media_header(atom: Atom) -> Result<(u32, u64)> {
    let mut input = Reader(atom.data);
    let (scale, wide) = track::timescale(&mut input)?;
    let duration = if wide {
        input.long()?
    } else {
        input.word()?.into()
    };
    input.take(4)?; // language and predefined
    Ok((scale, duration))
}

struct Span {
    first: i64,
    end: i64,
    decoded: i64,
}

impl Span {
    fn length(self, edit: Option<track::Edit>, scale: u32, declared: u64) -> Result<i64> {
        // Reordering can give VFR video a longer presentation than its
        // decode deltas. Validate the edit against the actual presented end.
        let length = if let Some(edit) = edit {
            edit.validate(self.first, self.end, scale)?;
            self.end
        } else if self.first < 0 {
            return Err(Error::UnsupportedEdit);
        } else if self.first == 0 {
            self.end
        } else {
            self.decoded
        };
        if declared != 0 && declared != length as u64 {
            return Err(Error::InvalidTiming);
        }
        Ok(length)
    }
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

fn timeline(samples: &mut [Sample], edit: i64, scale: u32) -> Result<Span> {
    let mut span = Span {
        first: i64::MAX,
        end: 0,
        decoded: 0,
    };
    for sample in samples {
        let decode = span.decoded.checked_sub(edit).ok_or(Error::Overflow)?;
        let presentation = decode.checked_add(sample.pts_us).ok_or(Error::Overflow)?;
        let end = presentation
            .checked_add(sample.duration_us)
            .ok_or(Error::Overflow)?;
        span.first = span.first.min(presentation);
        span.end = span.end.max(end);
        span.decoded = span
            .decoded
            .checked_add(sample.duration_us)
            .ok_or(Error::Overflow)?;
        sample.dts_us = micros(decode, scale)?;
        sample.pts_us = micros(presentation, scale)?;
        sample.duration_us = micros(sample.duration_us, scale)?;
        if sample.duration_us == 0 {
            return Err(Error::InvalidTiming);
        }
    }
    Ok(span)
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
