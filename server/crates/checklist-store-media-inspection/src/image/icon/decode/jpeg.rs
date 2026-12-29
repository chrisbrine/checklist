use super::{DECODE_BUDGET, IconError, MIB, Size, jpeg_frame};
use crate::image::JpegFrame;

const DCT_EDGE: usize = 8;

pub(super) fn inspect(bytes: &[u8]) -> Result<(Size, usize), IconError> {
    let frame = jpeg_frame(bytes).ok_or(IconError::Malformed)?;
    let size = Size(frame.size.0, frame.size.1).checked()?;
    let budget = check_budget(&frame)?;
    Ok((size, budget))
}

pub(in crate::image) fn check_budget(frame: &JpegFrame<'_>) -> Result<usize, IconError> {
    let (width, height) = frame.size;
    let (components, _) = frame.components.as_chunks::<3>();
    if !matches!(components.len(), 1 | 3 | 4) || !sampling(components).all(valid_sampling) {
        return Err(IconError::Malformed);
    }
    let estimate = peak_bytes(
        width as usize,
        height as usize,
        components,
        frame.coefficient_planes,
        frame.metadata_bytes,
    );
    estimate
        .filter(|&bytes| bytes <= DECODE_BUDGET)
        .ok_or(IconError::TooLarge)
}

fn peak_bytes(
    width: usize,
    height: usize,
    components: &[[u8; 3]],
    planes: bool,
    metadata: usize,
) -> Option<usize> {
    let output = width.checked_mul(height)?.checked_mul(3)?;
    let samples = decoder_samples(width, height, components, planes)?;
    let work = samples.checked_mul(size_of::<i16>())?;
    let raster = output.checked_add(work)?.checked_add(metadata)?;
    // Assembling Extended XMP or reading JpegDecoder::info can copy metadata
    // before the RGB output is allocated. The allowance covers small tables
    // and metadata bookkeeping, plus the resampled RGBA buffer after decode.
    raster.max(metadata.checked_mul(2)?).checked_add(MIB)
}

fn decoder_samples(
    width: usize,
    height: usize,
    components: &[[u8; 3]],
    planes: bool,
) -> Option<usize> {
    let (max_h, max_v) = sampling(components).fold((1, 1), |(max_h, max_v), (h, v)| {
        (max_h.max(h), max_v.max(v))
    });
    let (first_h, first_v) = sampling(components).next()?;
    let mut running_h = 1;
    let mut widest = 0;
    let mut row_samples = 0_usize;
    let mut blocks = 0_usize;
    for (index, (h, v)) in sampling(components).enumerate() {
        // zune-jpeg 0.5.15 misc.rs sets each component's stride using the
        // horizontal maximum seen so far. Plane allocation uses the final maxima.
        running_h = running_h.max(h);
        let columns = width.div_ceil(DCT_EDGE.checked_mul(running_h)?);
        let stride = columns.checked_mul(DCT_EDGE)?.checked_mul(h)?;
        widest = widest.max(stride);
        let rows = stride.checked_mul(v)?.checked_mul(DCT_EDGE)?;
        let work = if (max_h, max_v) == (1, 1) {
            0
        } else {
            let doubled = (first_h == 2 || first_v == 2) && index != 0 && (h, v) != (1, 1);
            upsample_samples(stride, v, (max_h.div_ceil(h), max_v.div_ceil(v)), doubled)?
        };
        row_samples = row_samples.checked_add(rows)?.checked_add(work)?;
        blocks = blocks.checked_add(h.checked_mul(v)?)?;
    }
    // The baseline scan scratch can coexist with the scratch of its separate
    // output pass. The unreset geometry also bounds the grayscale 1x1 reset.
    let scan_scratch = widest.checked_mul(DCT_EDGE + 1)?;
    let coefficients = if planes {
        let columns = width.div_ceil(DCT_EDGE.checked_mul(max_h)?);
        let rows = height.div_ceil(DCT_EDGE.checked_mul(max_v)?);
        columns
            .checked_mul(rows)?
            .checked_mul(64)?
            .checked_mul(blocks)?
    } else {
        0
    };
    row_samples
        .checked_add(scan_scratch)?
        .checked_add(coefficients)
}

fn upsample_samples(
    stride: usize,
    vertical: usize,
    scale: (usize, usize),
    doubled: bool,
) -> Option<usize> {
    // components.rs retains two rows, the first upsampled row and a destination.
    let ratio = scale.0.checked_mul(scale.1)?;
    let rows = stride.checked_mul(vertical)?;
    let saved = rows.checked_mul(2_usize.checked_add(ratio)?)?;
    let destination = stride
        .checked_mul(ratio)?
        .checked_mul(DCT_EDGE)?
        .checked_mul(1 + usize::from(doubled))?;
    // worker.rs may grow the horizontal destination to twice the raw MCU
    // row. During reallocation, the old and new capacities can coexist.
    let resized = rows.checked_mul(DCT_EDGE * 2)?;
    let peak = if scale == (2, 1) && resized > destination {
        destination.checked_add(resized.max(destination.checked_mul(2)?))?
    } else {
        destination
    };
    saved.checked_add(peak)
}

fn sampling(components: &[[u8; 3]]) -> impl Iterator<Item = (usize, usize)> {
    components.iter().map(|component| {
        (
            usize::from(component[1] >> 4),
            usize::from(component[1] & 15),
        )
    })
}

fn valid_sampling((h, v): (usize, usize)) -> bool {
    h.is_power_of_two() && h <= 4 && (1..=4).contains(&v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_divisible_vertical_sampling_uses_div_ceil() {
        // Component 0: 1x4, Component 1: 1x3 => max_v=4, v=3 => ceil(4/3) = 2 (not 1).
        let mixed = [[1, 0x14, 0], [2, 0x13, 1]];
        let stride = 512usize;
        let expected_c0 =
            stride * 4 * DCT_EDGE + upsample_samples(stride, 4, (1, 1), false).unwrap();
        let expected_c1_ceil =
            stride * 3 * DCT_EDGE + upsample_samples(stride, 3, (1, 2), false).unwrap();
        let expected_c1_trunc =
            stride * 3 * DCT_EDGE + upsample_samples(stride, 3, (1, 1), false).unwrap();
        let scan_scratch = stride * (DCT_EDGE + 1);
        let observed = decoder_samples(512, 512, &mixed, false).unwrap();
        assert_eq!(observed, expected_c0 + expected_c1_ceil + scan_scratch);
        assert!(observed > expected_c0 + expected_c1_trunc + scan_scratch);
    }
}
