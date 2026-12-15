//! Transient-budget charges for request bodies without a declared length.

use super::*;
use futures_util::stream;
use std::convert::Infallible;

/// A chunked JSON body of exactly `length` bytes, sent in `chunk`-byte frames.
fn chunked_body(length: usize, chunk: usize) -> Body {
    let padding = "x".repeat(length - r#"{"pad":""}"#.len());
    let text = format!(r#"{{"pad":"{padding}"}}"#);
    let frames: Vec<_> = text
        .as_bytes()
        .chunks(chunk)
        .map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
        .collect();
    Body::from_stream(stream::iter(frames))
}

#[tokio::test]
async fn chunked_bodies_stay_charged_for_their_allocated_capacity() {
    let budget = FrameBudget::default();
    let headers = HeaderMap::new();
    for (length, chunk) in [
        (11, 11),
        (2_113_536, 16 * 1024),
        (3_452_928, 400 * 1024),
        (ORDINARY_FRAME_BYTES, 1024 * 1024 + 3),
    ] {
        let body = chunked_body(length, chunk);
        let frame = budget
            .receive(&headers, body, FrameKind::Ordinary)
            .await
            .unwrap();
        let allocated = frame.text.capacity();
        assert_eq!(frame.as_bytes().len(), length);
        assert!(allocated <= ORDINARY_FRAME_BYTES, "{chunk}: {allocated}");
        let charged = frame._input.num_permits();
        assert!(charged >= allocated, "{chunk}: {charged} < {allocated}");
    }
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);
}

#[tokio::test]
async fn growing_a_chunked_body_charges_the_buffer_it_moves() {
    // Beyond the reservation for the frame, the budget holds `spare` bytes.
    // The second 600-byte chunk moves the first 600-byte buffer.
    let with_spare = |spare| FrameBudget {
        bytes: Arc::new(Semaphore::new(ORDINARY_FRAME_BYTES + spare)),
        ..FrameBudget::default()
    };
    let headers = HeaderMap::new();
    let (tight, enough) = (with_spare(599), with_spare(600));
    let refused = tight.receive(&headers, chunked_body(1200, 600), FrameKind::Ordinary);
    assert_eq!(refused.await.err(), Some(FrameError::Busy));
    let admitted = enough.receive(&headers, chunked_body(1200, 600), FrameKind::Ordinary);
    assert_eq!(admitted.await.unwrap().as_bytes().len(), 1200);
}

#[tokio::test]
async fn admission_validates_utf8_once_and_keeps_the_checked_text() {
    let budget = FrameBudget::default();
    let headers = HeaderMap::new();
    let invalid = Body::from(vec![0xff]);
    let refused = budget.receive(&headers, invalid, FrameKind::Ordinary).await;
    assert_eq!(refused.err(), Some(FrameError::Json));
    let text = Body::from("[\"é\"]");
    let frame = budget.receive(&headers, text, FrameKind::Ordinary).await;
    assert_eq!(frame.unwrap().text, "[\"é\"]");
}
