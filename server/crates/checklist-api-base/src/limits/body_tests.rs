//! Charged request body reads: growth stays within the caller's charge.

use super::*;
use axum::body::{Body, Bytes};
use futures_util::stream;
use std::convert::Infallible;

fn chunked(bytes: &[u8], chunk: usize) -> Body {
    let frames: Vec<_> = bytes
        .chunks(chunk)
        .map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
        .collect();
    Body::from_stream(stream::iter(frames))
}

/// Charge every buffer move and record the largest one.
fn recording(largest: &mut usize) -> impl FnMut(usize) -> Option<()> + '_ {
    move |bytes| {
        *largest = (*largest).max(bytes);
        Some(())
    }
}

#[tokio::test]
async fn chunked_growth_doubles_without_passing_the_charged_capacity() {
    let source = vec![b'x'; 3_452_928];
    for chunk in [1024, 16 * 1024, 400 * 1024, MIB + 3] {
        let mut largest_move = 0;
        let read = read_charged_body(
            chunked(&source, chunk),
            4 * MIB,
            None,
            recording(&mut largest_move),
        );
        let bytes = read.await.unwrap();
        assert_eq!(bytes, source);
        assert!(bytes.capacity() <= 4 * MIB, "{chunk}: {}", bytes.capacity());
        // Growth charged each buffer it moved, which stayed below the result.
        assert!(
            largest_move > 0 && largest_move < bytes.capacity(),
            "{chunk}"
        );
    }
}

#[tokio::test]
async fn declared_bodies_are_allocated_once_and_exactly() {
    let mut moves = 0;
    let count = |_| {
        moves += 1;
        Some(())
    };
    let bytes = read_charged_body(chunked(b"[1,2,3]", 2), 7, Some(7), count).await;
    assert_eq!(bytes.unwrap().capacity(), 7);
    assert_eq!(moves, 0);
}

#[tokio::test]
async fn charged_reads_refuse_overflow_wrong_length_and_an_uncharged_move() {
    let free = |_| Some(());
    let over = read_charged_body(chunked(b"[1,2,3]", 2), 6, None, free).await;
    assert_eq!(over.err(), Some(BodyError::TooLarge));
    let short = read_charged_body(chunked(b"[1]", 2), 7, Some(7), free).await;
    assert_eq!(short.err(), Some(BodyError::Length));
    // The second chunk must move the first buffer, and that charge fails.
    let refuse_moves = |bytes| (bytes == 0).then_some(());
    let busy = read_charged_body(chunked(b"[1,2,3]", 4), 64, None, refuse_moves).await;
    assert_eq!(busy.err(), Some(BodyError::Busy));
}
