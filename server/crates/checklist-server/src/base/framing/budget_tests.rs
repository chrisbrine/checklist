//! Transient-budget charges for chunked request bodies and projected outputs.

use super::*;
use checklist_api::base::limits::{ORDINARY_FRAME_BYTES, ORDINARY_OUTPUT_BYTES, TRANSIENT_BYTES};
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
            TRANSIENT_BYTES - ORDINARY_OUTPUT_BYTES
        );
        return Ok(());
    }
    let mut remaining = length;
    while remaining > 0 {
        let step = remaining.min(chunk);
        output.write_all(&block[..step])?;
        assert_eq!(
            budget.bytes.available_permits(),
            TRANSIENT_BYTES - ORDINARY_OUTPUT_BYTES
        );
        remaining -= step;
    }
    Ok(())
}

fn budget_with_spare(spare: usize) -> FrameBudget {
    FrameBudget {
        bytes: Arc::new(Semaphore::new(ORDINARY_OUTPUT_BYTES + spare)),
        ..FrameBudget::default()
    }
}

#[test]
fn projected_outputs_stay_charged_for_their_allocated_capacity() {
    let budget = FrameBudget::default();
    let cases = [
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
    ];
    for (length, chunk) in cases {
        let projection = budget
            .project(|output| write_projected_chunks(output, length, chunk, &budget))
            .unwrap();
        let allocated = projection.bytes.capacity();
        let charged = projection._permit.num_permits();
        assert_eq!(projection.as_ref().len(), length);
        assert!(
            allocated <= ORDINARY_OUTPUT_BYTES,
            "{length}/{chunk}: {allocated}"
        );
        assert!(
            charged >= allocated,
            "{length}/{chunk}: {charged} < {allocated}"
        );
        assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES - charged);
        if (length, chunk) == (1800, 600) {
            assert_eq!(allocated, 2400);
            assert_eq!(charged, allocated);
        }
        drop(projection);
        assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);
    }
}

#[test]
fn projection_writer_caps_growth_and_holds_permits_at_every_step() {
    let budget = FrameBudget::default();
    let permit = budget.reserve(ORDINARY_OUTPUT_BYTES).unwrap();
    let mut writer = ProjectionWriter {
        budget: &budget,
        bytes: Vec::new(),
        permit,
        error: None,
    };
    let chunk = vec![b'a'; 400 * 1024];
    let mut saw_slack = false;
    while writer.bytes.len() < ORDINARY_OUTPUT_BYTES {
        let step = chunk.len().min(ORDINARY_OUTPUT_BYTES - writer.bytes.len());
        let written = writer.write(&chunk[..step]).unwrap();
        assert_eq!(written, step);
        let allocated = writer.bytes.capacity();
        let held = writer.permit.num_permits();
        assert!(
            allocated <= ORDINARY_OUTPUT_BYTES,
            "capacity exceeded limit: {allocated}"
        );
        assert!(held >= allocated, "held {held} < allocated {allocated}");
        assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES - held);
        saw_slack |= allocated > writer.bytes.len();
    }
    assert!(saw_slack);
    assert_eq!(writer.bytes.len(), ORDINARY_OUTPUT_BYTES);
    assert_eq!(writer.bytes.capacity(), ORDINARY_OUTPUT_BYTES);
    drop(writer);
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

    let tight = budget_with_spare(first - 1);
    assert_eq!(write_two(&tight).err(), Some(FrameError::Busy));
    assert_eq!(
        tight.bytes.available_permits(),
        ORDINARY_OUTPUT_BYTES + first - 1
    );

    let enough = budget_with_spare(first);
    let projection = write_two(&enough).unwrap();
    assert_eq!(projection.as_ref().len(), first + second);
    assert_eq!(projection.bytes.capacity(), expected_cap);
    assert_eq!(projection._permit.num_permits(), expected_cap);
    drop(projection);
    assert_eq!(
        enough.bytes.available_permits(),
        ORDINARY_OUTPUT_BYTES + first
    );
}

#[test]
fn growing_a_projected_output_charges_the_buffer_it_moves() {
    assert_move_charge(600, 600, 1200);
    assert_move_charge(3_000_000, 100, ORDINARY_OUTPUT_BYTES);

    let exact_single = budget_with_spare(0);
    let full = vec![b'z'; ORDINARY_OUTPUT_BYTES];
    let single = exact_single
        .project(|output| output.write_all(&full))
        .unwrap();
    assert_eq!(single.bytes.capacity(), ORDINARY_OUTPUT_BYTES);
    assert_eq!(single._permit.num_permits(), ORDINARY_OUTPUT_BYTES);
    drop(single);
    assert_eq!(
        exact_single.bytes.available_permits(),
        ORDINARY_OUTPUT_BYTES
    );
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
    let under_budget = FrameBudget {
        bytes: Arc::new(Semaphore::new(ORDINARY_OUTPUT_BYTES - 1)),
        ..FrameBudget::default()
    };
    let mut invoked = false;
    let refused = under_budget.project(|_| {
        invoked = true;
        Ok(())
    });
    assert_eq!(refused.err(), Some(FrameError::Busy));
    assert!(!invoked);
    assert_eq!(
        under_budget.bytes.available_permits(),
        ORDINARY_OUTPUT_BYTES - 1
    );

    let budget = FrameBudget::default();
    let over = vec![b'x'; ORDINARY_OUTPUT_BYTES + 1];
    assert_eq!(
        budget.project(|output| output.write_all(&over)).err(),
        Some(FrameError::TooLarge)
    );
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);

    let chunked_over = budget.project(|output| {
        output.write_all(&over[..ORDINARY_OUTPUT_BYTES])?;
        output.write_all(b"!")
    });
    assert_eq!(chunked_over.err(), Some(FrameError::TooLarge));
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);

    let interrupted = budget.project(|output| {
        output.write_all(b"partial")?;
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

    let tight = budget_with_spare(0);
    let swallowed_busy = tight.project(|output| {
        output.write_all(b"abcd")?;
        assert!(output.write(b"efgh").is_err());
        assert!(output.write(b"x").is_err());
        Ok(())
    });
    assert_eq!(swallowed_busy.err(), Some(FrameError::Busy));
    assert_eq!(tight.bytes.available_permits(), ORDINARY_OUTPUT_BYTES);
}
