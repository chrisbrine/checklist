//! Transient-budget charges for chunked request bodies and projected outputs.

use super::*;
use crate::limits::{ORDINARY_FRAME_BYTES, ORDINARY_OUTPUT_BYTES, TRANSIENT_BYTES};
use futures_util::stream;
use serde_json::json;
use std::convert::Infallible;
use std::io::Write;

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

fn write_projected_chunks(
    output: &mut dyn io::Write,
    length: usize,
    chunk: usize,
    budget: &FrameBudget,
) -> io::Result<()> {
    let block = vec![b'x'; chunk.min(length).max(1)];
    if length == 0 {
        let written = output.write(&[])?;
        assert_eq!(written, 0);
        assert_eq!(
            budget.bytes.available_permits(),
            TRANSIENT_BYTES - PROJECTION_CHUNK_BYTES
        );
        return Ok(());
    }
    let mut remaining = length;
    while remaining > 0 {
        let step = remaining.min(chunk);
        output.write_all(&block[..step])?;
        assert!(budget.bytes.available_permits() < TRANSIENT_BYTES);
        remaining -= step;
    }
    Ok(())
}

fn budget_with_total(total: usize) -> FrameBudget {
    FrameBudget {
        bytes: Arc::new(Semaphore::new(total)),
        ..FrameBudget::default()
    }
}

#[test]
fn projected_outputs_stay_charged_for_their_allocated_capacity() {
    let budget = FrameBudget::default();
    for (length, chunk) in [
        (0, 1),
        (1, 1),
        (11, 11),
        (1800, 600),
        (100_000, 7_000),
        (2_113_536, 16 * 1024),
        (3_452_928, 400 * 1024),
        (ORDINARY_OUTPUT_BYTES - 1, 300 * 1024),
        (ORDINARY_OUTPUT_BYTES, 1024 * 1024 + 3),
        (ORDINARY_OUTPUT_BYTES, ORDINARY_OUTPUT_BYTES),
    ] {
        let p = budget
            .project(|o| write_projected_chunks(o, length, chunk, &budget))
            .unwrap();
        let (alloc, charged) = (p.bytes.capacity(), p._permit.num_permits());
        assert_eq!(p.as_ref().len(), length);
        assert!(alloc <= ORDINARY_OUTPUT_BYTES && charged >= alloc);
        assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES - charged);
        assert!((length, chunk) != (1800, 600) || (alloc, charged) == (2400, 2400));
        drop(p);
        assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);
    }
}

#[test]
fn projection_writer_caps_growth_and_holds_permits_at_every_step() {
    let budget = FrameBudget::default();
    let mut writer =
        ChargedWriter::new(Some(&budget), ORDINARY_OUTPUT_BYTES, PROJECTION_CHUNK_BYTES).unwrap();
    let chunk = vec![b'a'; 400 * 1024];
    let mut saw_slack = false;
    while writer.as_slice().len() < ORDINARY_OUTPUT_BYTES {
        let step = chunk
            .len()
            .min(ORDINARY_OUTPUT_BYTES - writer.as_slice().len());
        assert_eq!(writer.write(&chunk[..step]).unwrap(), step);
        let (used, len) = (
            TRANSIENT_BYTES - budget.bytes.available_permits(),
            writer.as_slice().len(),
        );
        assert!(used >= len && used <= ORDINARY_OUTPUT_BYTES);
        saw_slack |= used > len;
    }
    assert!(saw_slack);
    let (bytes, permit) = writer.finish(None).unwrap();
    assert_eq!(bytes.len(), ORDINARY_OUTPUT_BYTES);
    assert_eq!(bytes.capacity(), ORDINARY_OUTPUT_BYTES);
    assert_eq!(permit.unwrap().num_permits(), ORDINARY_OUTPUT_BYTES);
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);
}

fn assert_move_charge(first: usize, second: usize, expected_cap: usize) {
    let write_two = |budget: &FrameBudget| {
        let a = vec![b'a'; first];
        let b = vec![b'b'; second];
        budget.project(|output| {
            output.write_all(&a)?;
            output.write_all(&b)
        })
    };

    let tight = budget_with_total(expected_cap + first - 1);
    assert_eq!(write_two(&tight).err(), Some(FrameError::Busy));
    assert_eq!(tight.bytes.available_permits(), expected_cap + first - 1);

    let enough = budget_with_total(expected_cap + first);
    let p = write_two(&enough).unwrap();
    assert_eq!(
        (
            p.as_ref().len(),
            p.bytes.capacity(),
            p._permit.num_permits()
        ),
        (first + second, expected_cap, expected_cap)
    );
    drop(p);
    assert_eq!(enough.bytes.available_permits(), expected_cap + first);
}

#[test]
fn growing_a_projected_output_charges_the_buffer_it_moves() {
    assert_move_charge(20_000, 20_000, 40_000);
    assert_move_charge(3_000_000, 100, ORDINARY_OUTPUT_BYTES);
    let exact = budget_with_total(ORDINARY_OUTPUT_BYTES);
    let full = vec![b'z'; ORDINARY_OUTPUT_BYTES];
    let single = exact.project(|o| o.write_all(&full)).unwrap();
    assert_eq!(
        (single.bytes.capacity(), single._permit.num_permits()),
        (ORDINARY_OUTPUT_BYTES, ORDINARY_OUTPUT_BYTES)
    );
    drop(single);
    assert_eq!(exact.bytes.available_permits(), ORDINARY_OUTPUT_BYTES);
}

fn encode_barrier_json(
    budget: &FrameBudget,
    barrier: &std::sync::Barrier,
    payload: &serde_json::Value,
) -> Projection {
    budget
        .project(|output| {
            output.write_all(b"{\"data\":")?;
            barrier.wait();
            serde_json::to_writer(&mut *output, payload).map_err(io::Error::other)?;
            output.write_all(b"}")
        })
        .unwrap()
}

#[test]
fn project_supports_more_than_32_concurrent_json_responses_up_to_ordinary_cap() {
    let budget = FrameBudget::default();
    let n = limits::ORDINARY_REQUESTS;
    assert!(n > 32);
    let barrier = Arc::new(std::sync::Barrier::new(n));
    let payload = json!({"status": "ok", "items": ["a", "b", "c"]});
    let handles: Vec<_> = (0..n)
        .map(|_| {
            let (budget, barrier, payload) = (budget.clone(), barrier.clone(), payload.clone());
            std::thread::spawn(move || encode_barrier_json(&budget, &barrier, &payload))
        })
        .collect();
    let projections: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(projections.len(), n);
    drop(projections);
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);
}

#[test]
fn project_json_charges_capacity_and_releases_when_response_drops() {
    let budget = FrameBudget::default();
    let payloads = [
        json!({"ok": true}),
        json!(
            (0..200)
                .map(|index| format!("item-{index:04}"))
                .collect::<Vec<_>>()
        ),
        json!({"blob": "x".repeat(3_000_000)}),
    ];
    for payload in payloads {
        let projection = budget.project_json(&payload).unwrap();
        let allocated = projection.bytes.capacity();
        let charged = projection._permit.num_permits();
        assert!(allocated <= ORDINARY_OUTPUT_BYTES);
        assert!(charged >= allocated, "{charged} < {allocated}");
        assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES - charged);
        let response = projection.into_response();
        assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES - charged);
        drop(response);
        assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);
    }
}

#[test]
fn projected_output_errors_and_overflow_release_all_permits() {
    let under_budget = budget_with_total(PROJECTION_CHUNK_BYTES - 1);
    let mut invoked = false;
    let refused = under_budget.project(|_| {
        invoked = true;
        Ok(())
    });
    assert_eq!((refused.err(), invoked), (Some(FrameError::Busy), false));
    assert_eq!(
        under_budget.bytes.available_permits(),
        PROJECTION_CHUNK_BYTES - 1
    );

    let budget = FrameBudget::default();
    let over = vec![b'x'; ORDINARY_OUTPUT_BYTES + 1];
    assert_eq!(
        budget.project(|o| o.write_all(&over)).err(),
        Some(FrameError::TooLarge)
    );
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);

    let chunked_over = budget.project(|o| {
        o.write_all(&over[..ORDINARY_OUTPUT_BYTES])?;
        o.write_all(b"!")
    });
    assert_eq!(chunked_over.err(), Some(FrameError::TooLarge));
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);

    let interrupted = budget.project(|o| {
        o.write_all(b"partial")?;
        Err(io::Error::other("encoder failure"))
    });
    assert_eq!(interrupted.err(), Some(FrameError::Interrupted));
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);
}

#[test]
fn swallowed_projection_writer_errors_preserve_first_failure() {
    let budget = FrameBudget::default();
    let over = vec![b'x'; ORDINARY_OUTPUT_BYTES + 1];
    let swallowed_overflow = budget.project(|output| {
        assert!(output.write(&over).is_err());
        assert!(output.write(b"a").is_err());
        Ok(())
    });
    assert_eq!(swallowed_overflow.err(), Some(FrameError::TooLarge));
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);

    let tight = budget_with_total(PROJECTION_CHUNK_BYTES);
    let block = vec![b'a'; PROJECTION_CHUNK_BYTES];
    let swallowed_busy = tight.project(|output| {
        output.write_all(&block)?;
        assert!(output.write(b"efgh").is_err());
        assert!(output.write(b"x").is_err());
        Ok(())
    });
    assert_eq!(swallowed_busy.err(), Some(FrameError::Busy));
    assert_eq!(tight.bytes.available_permits(), PROJECTION_CHUNK_BYTES);
}
