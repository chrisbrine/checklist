use super::{
    manifest::{LINUX, Manifest, Release, timestamp},
    signature::{Pins, canonical},
};
use checklist_desktop_core::UpdateStream;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    stream: UpdateStream,
    sequence: i64,
    payload: String,
    detached: String,
}
#[derive(Deserialize)]
struct Vectors {
    pins: Pins,
    at: String,
    cases: Vec<Case>,
}

fn vectors() -> Vectors {
    serde_json::from_str(include_str!(
        "../../../../scripts/release/test_vectors.json"
    ))
    .unwrap()
}

#[test]
fn python_publisher_vectors_verify_over_original_bytes() {
    let v = vectors();
    let at = timestamp(&v.at).unwrap();
    assert_eq!(v.cases.len(), 2);
    for case in v.cases {
        let verify = |payload: &str, detached: &str, stream| {
            Manifest::verify(payload.as_bytes(), detached.as_bytes(), &v.pins, stream, at)
        };
        let (doc, release) = verify(&case.payload, &case.detached, case.stream).unwrap();
        assert_eq!(release.sequence, case.sequence);
        assert_eq!(doc.sums().lines().count(), 11);
        assert_eq!(
            doc.artifact("desktop", LINUX).unwrap().filename,
            "desktop-linux-amd64.tar.gz"
        );
        assert!(doc.compatible("070268").is_err());
        doc.compatible("070269").unwrap();
        assert!(release.advances(Some(&release)).is_err());
        let other = match case.stream {
            UpdateStream::Testing => UpdateStream::Nightly,
            UpdateStream::Nightly => UpdateStream::Testing,
        };
        assert!(verify(&case.payload, &case.detached, other).is_err());
        assert!(verify(case.payload.trim_end(), &case.detached, case.stream).is_err());
        assert!(
            verify(
                &case.payload.replace("070269", "070268"),
                &case.detached,
                case.stream
            )
            .is_err()
        );
        assert!(
            verify(
                &case.payload,
                &case.detached.replace("release", "other"),
                case.stream
            )
            .is_err()
        );
        assert!(
            verify(
                &case.payload,
                &case.detached.replace("31153c", "31153d"),
                case.stream
            )
            .is_err()
        );
        let mut sig = case.detached;
        let index = sig.len() - 4;
        let digit = if sig.as_bytes()[index] == b'0' {
            "1"
        } else {
            "0"
        };
        sig.replace_range(index..index + 1, digit);
        assert!(verify(&case.payload, &sig, case.stream).is_err());
    }
}

#[test]
fn reject_ambiguous_encodings() {
    for raw in [
        "{}",
        "{}\r\n",
        "{}\n\n",
        "{\"a\":1,\"a\":1}\n",
        "{\"z\":1,\"a\":2}\n",
        "{ \"a\":1}\n",
    ] {
        assert!(canonical::<serde_json::Value>(raw.as_bytes()).is_err());
    }
}

#[test]
fn compare_numerically_and_reject_downgrades() {
    let release = |base: &str, sequence| Release {
        version: format!("{base}-testing.20261229.{sequence}"),
        sequence,
        stream: UpdateStream::Testing,
        digest: String::new(),
    };
    let old = release("1.9.0", 9);
    release("1.10.0", 10).advances(Some(&old)).unwrap();
    assert!(release("1.8.9", 10).advances(Some(&old)).is_err());
    assert!(release("2.0.0", 9).advances(Some(&old)).is_err());
}

#[test]
fn unknown_stream_cannot_reach_the_feed() {
    assert!(serde_json::from_str::<UpdateStream>(r#""stable""#).is_err());
    assert!(
        serde_json::from_str::<checklist_desktop_core::UpdateAction>(
            r#"{"action":"switch_stream","stream":"stable"}"#
        )
        .is_err()
    );
}
