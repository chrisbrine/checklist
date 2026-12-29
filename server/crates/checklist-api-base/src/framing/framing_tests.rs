use super::*;
use crate::limits::{ORDINARY_OUTPUT_BYTES, TRANSIENT_BYTES};
use axum::{body::Body, http::HeaderMap};
use serde_json::json;

#[tokio::test]
async fn json_frame_rejects_duplicate_keys_once_at_ingress() {
    let budget = FrameBudget::default();
    let headers = HeaderMap::new();
    for dup in [
        r#"{"a":1,"a":2}"#,
        r#"{"a":1,"\u0061":2}"#,
        r#"{"outer":{"k":true,"k":false}}"#,
    ] {
        let err = budget
            .receive(&headers, Body::from(dup), FrameKind::Ordinary)
            .await
            .err();
        assert_eq!(err, Some(FrameError::Json), "{dup}");
    }
    let ok = budget
        .receive(
            &headers,
            Body::from(r#"{"a":1,"b":{"a":2}}"#),
            FrameKind::Ordinary,
        )
        .await
        .unwrap();
    assert_eq!(ok.as_str(), r#"{"a":1,"b":{"a":2}}"#);
    assert!(ok.decoded_charge() > 0);
}

#[test]
fn charged_writer_presizes_json_output_without_small_realloc_churn() {
    let budget = FrameBudget::default();
    let payload = json!({"items": (0..100).map(|i| format!("row-{i:04}")).collect::<Vec<_>>()});
    let proj = budget.project_json(&payload).unwrap();
    assert!(proj.as_ref().len() < PROJECTION_CHUNK_BYTES);
    assert_eq!(proj.bytes.capacity(), PROJECTION_CHUNK_BYTES);
    assert_eq!(proj._permit.num_permits(), PROJECTION_CHUNK_BYTES);
    drop(proj);
    assert_eq!(budget.bytes.available_permits(), TRANSIENT_BYTES);

    let mut hinted = ChargedWriter::with_hint(
        Some(&budget),
        ORDINARY_OUTPUT_BYTES,
        PROJECTION_CHUNK_BYTES,
        150 * 1024,
    )
    .unwrap();
    let block = vec![b'x'; 140 * 1024];
    hinted.push(&block).unwrap();
    let (bytes, permit) = hinted.finish(None).unwrap();
    assert_eq!(bytes.capacity(), 150 * 1024);
    assert_eq!(permit.unwrap().num_permits(), 150 * 1024);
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

    let tight = FrameBudget {
        bytes: Arc::new(Semaphore::new(PROJECTION_CHUNK_BYTES)),
        ..FrameBudget::default()
    };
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
