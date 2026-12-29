//! JSON number frames through the shared request framing (moved to
//! `checklist-api-base` by CL-787) and, in fixture builds, the stored parts route.

use super::framing::{FrameBudget, FrameError, FrameKind, JsonFrame};
use axum::{body::Body, http::HeaderMap};
use serde_json::Value;
use std::sync::Arc;

type NumberCase = (
    String,
    bool,
    Option<&'static str>,
    bool,
    Option<&'static str>,
);

fn cases() -> Vec<NumberCase> {
    let fixture = include_str!("../../../checklist-api-base/tests/fixtures/json-numbers.json");
    serde_json::from_str(fixture).unwrap()
}

#[tokio::test]
async fn json_number_frames_keep_finite_tokens_and_refuse_overflow() {
    check_frames(FrameKind::Ordinary).await;
    check_frames(FrameKind::Document).await;
}

async fn check_frames(kind: FrameKind) {
    let budget = FrameBudget::default();
    for (token, finite, _, _, spelling) in cases() {
        let input = format!(r#"{{"value":[{token}]}}"#);
        let result = budget
            .receive(&HeaderMap::new(), Body::from(input.clone()), kind)
            .await;
        assert_frame(result, &input, finite, spelling.unwrap_or(&token));
    }
}

#[cfg(feature = "difftest-fixture")]
#[test]
fn json_number_reassembled_parts_use_frame_admission() {
    use crate::base::parts::StoredParts;
    use ring::digest::{SHA256, digest};

    let budget = FrameBudget::default();
    for (token, finite, _, _, spelling) in cases() {
        let input = format!(r#"{{"value":[{token}]}}"#);
        let bytes = input.as_bytes();
        let sha256 = digest(&SHA256, bytes).as_ref().try_into().unwrap();
        let split = bytes.len() / 2;
        let payload = StoredParts::begin(budget.clone(), bytes.len(), 2, sha256)
            .unwrap()
            .push(0, &bytes[..split])
            .unwrap()
            .push(1, &bytes[split..])
            .unwrap()
            .finish()
            .unwrap();
        assert_frame(
            payload.into_json(),
            &input,
            finite,
            spelling.unwrap_or(&token),
        );
    }
}

fn assert_frame(result: Result<JsonFrame, FrameError>, input: &str, finite: bool, retained: &str) {
    if finite {
        let frame = Arc::new(result.unwrap());
        assert_eq!(frame.as_bytes(), input.as_bytes());
        let decoded = frame.decode::<Value>().unwrap();
        let plain: Value = serde_json::from_str(input).unwrap();
        assert_eq!(&*decoded, &plain, "{input}");
        let exact = serde_json::from_str::<Value>("1.00").unwrap()
            != serde_json::from_str::<Value>("1.0").unwrap();
        if exact {
            assert_eq!(decoded.to_string(), format!(r#"{{"value":[{retained}]}}"#));
        }
    } else {
        assert_eq!(result.err(), Some(FrameError::Json), "{input}");
    }
}
