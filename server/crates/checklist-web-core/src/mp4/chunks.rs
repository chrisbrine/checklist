use super::boxes::{Atom, Boxes, Reader};
use super::{Error, Result, Sample};
use std::ops::Range;

pub(super) fn samples(table: &Boxes, root: &Boxes) -> Result<Vec<Sample>> {
    let mut samples = sizes(table.either(b"stsz", b"stz2")?)?;
    let offsets = table.either(b"stco", b"co64")?;
    let mut input = Reader(offsets.data);
    input.version(0)?;
    let count = input.count()?;
    let layout = layout(table.one(b"stsc")?, count, samples.len())?;
    let media: Vec<_> = root
        .all(*b"mdat")
        .map(|m| m.start..m.start + m.data.len())
        .collect();
    place(
        input,
        &offsets.kind == b"co64",
        &layout,
        &media,
        &mut samples,
    )?;
    sync(table.optional(b"stss")?, &mut samples)?;
    Ok(samples)
}

fn locate(chunk: &mut [Sample], start: usize, media: &[Range<usize>]) -> Result<Range<usize>> {
    let index = media.partition_point(|range| range.end <= start);
    let range = media
        .get(index)
        .filter(|r| r.contains(&start))
        .ok_or(Error::OutsideMedia)?;
    let mut offset = start;
    for sample in chunk {
        sample.offset = offset;
        offset = offset.checked_add(sample.size).ok_or(Error::Overflow)?;
        if offset > range.end {
            return Err(Error::OutsideMedia);
        }
    }
    Ok(start..offset)
}

fn sizes(atom: Atom) -> Result<Vec<Sample>> {
    let mut input = Reader(atom.data);
    input.version(0)?;
    let field = input.word()?;
    let count = input.count()?;
    let compact = &atom.kind == b"stz2";
    if count == 0 || (compact && !matches!(field, 4 | 8 | 16)) {
        return Err(Error::InvalidTable);
    }
    let mut samples = Vec::with_capacity(count);
    let mut packed = 0;
    for index in 0..count {
        let size = read_size(&mut input, compact, field, index, &mut packed)?;
        if size == 0 {
            return Err(Error::InvalidTable);
        }
        samples.push(Sample {
            size: size as usize,
            ..Sample::default()
        });
    }
    input.finish()?;
    Ok(samples)
}

/// Expand sample-to-chunk runs only after checking their sample budget.
fn layout(atom: Atom, chunks: usize, samples: usize) -> Result<Vec<usize>> {
    let mut reader = Reader(atom.data);
    reader.version(0)?;
    let runs = reader.count()?;
    first_run(&mut reader, runs, chunks, samples)?;
    let mut result = Vec::with_capacity(chunks);
    let mut remaining = samples;
    for run in 1..=runs {
        let (end, length) = chunk_run(&mut reader, result.len(), chunks, run == runs)?;
        let total = (end - result.len())
            .checked_mul(length)
            .ok_or(Error::Overflow)?;
        remaining = remaining.checked_sub(total).ok_or(Error::InvalidTable)?;
        result.resize(end, length);
    }
    reader.finish()?;
    (remaining == 0)
        .then_some(result)
        .ok_or(Error::InvalidTable)
}

fn sync(atom: Option<Atom>, samples: &mut [Sample]) -> Result<()> {
    let Some(atom) = atom else {
        for sample in samples {
            sample.is_keyframe = true;
        }
        return Ok(());
    };
    let mut reader = Reader(atom.data);
    reader.version(0)?;
    let mut previous = 0;
    for _ in 0..reader.count()? {
        let index = reader.count()?;
        if index <= previous || index > samples.len() {
            return Err(Error::InvalidTable);
        }
        samples[index - 1].is_keyframe = true;
        previous = index;
    }
    reader.finish()
}

fn place(
    mut input: Reader,
    wide: bool,
    layout: &[usize],
    media: &[Range<usize>],
    samples: &mut [Sample],
) -> Result<()> {
    let mut pending = samples;
    let mut ranges = Vec::with_capacity(layout.len());
    for &length in layout {
        let offset = if wide {
            usize::try_from(input.long()?).map_err(|_| Error::Overflow)?
        } else {
            input.word()? as usize
        };
        let (chunk, rest) = pending
            .split_at_mut_checked(length)
            .ok_or(Error::InvalidTable)?;
        pending = rest;
        ranges.push(locate(chunk, offset, media)?);
    }
    input.finish()?;
    ranges.sort_unstable_by_key(|r| r.start);
    if ranges.windows(2).any(|pair| pair[0].end > pair[1].start) {
        return Err(Error::Overlap);
    }
    Ok(())
}

fn read_size(
    input: &mut Reader,
    compact: bool,
    field: u32,
    index: usize,
    packed: &mut u8,
) -> Result<u32> {
    Ok(match (compact, field) {
        (false, 0) => input.word()?,
        (false, fixed) => fixed,
        (true, 16) => input.short()?.into(),
        (true, 8) => input.byte()?.into(),
        _ if index.is_multiple_of(2) => {
            *packed = input.byte()?;
            u32::from(*packed >> 4)
        }
        _ => u32::from(*packed & 15),
    })
}

fn first_run(reader: &mut Reader, runs: usize, chunks: usize, samples: usize) -> Result<()> {
    if runs == 0 || runs > chunks || chunks > samples || reader.word()? != 1 {
        return Err(Error::InvalidTable);
    }
    Ok(())
}

fn chunk_run(
    reader: &mut Reader,
    start: usize,
    chunks: usize,
    last: bool,
) -> Result<(usize, usize)> {
    let length = reader.count()?;
    if length == 0 || reader.word()? != 1 {
        return Err(Error::InvalidTable);
    }
    let end = if last {
        chunks
    } else {
        reader.count()?.checked_sub(1).ok_or(Error::InvalidTable)?
    };
    if end <= start || end > chunks {
        return Err(Error::InvalidTable);
    }
    Ok((end, length))
}
