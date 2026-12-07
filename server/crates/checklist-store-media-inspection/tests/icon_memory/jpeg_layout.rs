use super::{MEMORY, assert_peak, measure_decode};
use checklist_store_media_inspection::{
    IconError, PreparedProjectIcon, normalize_project_icon, project_icon_decoded_bytes,
};

#[test]
fn jpeg_sequential_cmyk_mixed_sampling() {
    let result = measure_mixed_sampling(
        include_bytes!("../../fixtures/icon-sequential-cmyk-mixed-2048x32.jpg"),
        32,
    );
    // The generic sampler reports missing samples after allocating its rows.
    assert_eq!(result.unwrap_err(), IconError::Malformed);
}

#[test]
fn jpeg_sequential_cmyk_at_limit() {
    assert_peak(include_bytes!(
        "../../fixtures/icon-sequential-cmyk-2048.jpg"
    ));
}

#[test]
fn jpeg_sequential_cmyk_mixed_sampling_at_limit() {
    measure_mixed_sampling(
        include_bytes!("../../fixtures/icon-sequential-cmyk-mixed-2048.jpg"),
        2048,
    )
    .unwrap();
}

fn measure_mixed_sampling(bytes: &[u8], height: usize) -> Result<(), IconError> {
    let (result, peak) = measure_decode(bytes);
    assert!(peak > 2048 * height * 3 + 1024 * 1024);
    result
}

#[test]
fn jpeg_sequential_ycbcr_restart_and_odd_edges() {
    assert_peak(include_bytes!(
        "../../fixtures/icon-sequential-ycbcr-restart.jpg"
    ));
}

#[test]
fn jpeg_progressive_subsampled_ycbcr_at_limit() {
    assert_peak(include_bytes!(
        "../../fixtures/icon-progressive-ycbcr-2048.jpg"
    ));
}

#[test]
fn jpeg_progressive_sampled_grayscale() {
    assert_peak(include_bytes!(
        "../../fixtures/icon-progressive-gray-sampled.jpg"
    ));
}

#[test]
fn jpeg_progressive_cmyk_padded_mcus_at_limit() {
    assert_peak(include_bytes!(
        "../../fixtures/icon-progressive-cmyk-vertical-2048.jpg"
    ));
}

#[test]
fn jpeg_progressive_cmyk_refuses_over_budget_before_decode() {
    let source = include_bytes!("../../fixtures/icon-progressive-cmyk-2048.jpg");
    let mut bytes = source[..2].to_vec();
    for component in 1..=50 {
        bytes.extend_from_slice(b"\xff\xe2\xff\xffICC_PROFILE\0");
        bytes.extend_from_slice(&[component, 50]);
        bytes.resize(bytes.len() + 65_519, 0);
    }
    bytes.extend_from_slice(&source[2..]);

    MEMORY.set(Some((0, 0)));
    let charge = project_icon_decoded_bytes(&bytes);
    let decoded = normalize_project_icon(&bytes);
    let allocations = MEMORY.replace(None);
    assert_eq!(charge, Err(IconError::TooLarge));
    assert_eq!(decoded, Err(IconError::TooLarge));
    assert_eq!(allocations, Some((0, 0)));
    assert_eq!(
        PreparedProjectIcon::prepare(bytes).err(),
        Some(IconError::TooLarge)
    );
}
