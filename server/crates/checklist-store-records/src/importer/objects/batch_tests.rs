use super::super::MULTIPART_PENDING;
use super::*;

fn blob() -> bundle::Blob {
    let sha256 = "00".repeat(32);
    let line =
        serde_json::json!({"path": "managed/x", "bytes": "1", "sha256": sha256, "record_count": 0});
    serde_json::from_value(line).unwrap()
}

fn item<'a>(blob: &'a bundle::Blob, key: &str) -> Item<'a> {
    let proof = FileProof {
        bytes: 1,
        sha256: [0; 32],
    };
    Item::new(blob, key.to_owned(), Path::from(key), proof)
}

#[test]
fn repeated_key_closes_the_batch_before_its_second_copy() {
    let blob = blob();
    let mut batch = ObjectBatch::new(ObjectPhase::Staging);
    assert!(!batch.closes_before("a"));
    batch.1.push(item(&blob, "a"));
    assert!(!batch.closes_before("b"));
    batch.1.push(item(&blob, "b"));
    assert!(batch.closes_before("a"));
    assert!(batch.closes_before("b"));
    assert!(!batch.closes_before("c"));
}

#[test]
fn full_batch_closes_before_the_next_key() {
    let blob = blob();
    let mut batch = ObjectBatch::new(ObjectPhase::Final);
    for index in 0..BATCH_ROWS - 1 {
        batch.1.push(item(&blob, &format!("key-{index}")));
    }
    assert!(!batch.closes_before("next"));
    batch.1.push(item(&blob, "last"));
    assert!(batch.closes_before("next"));
}

#[test]
fn resumed_copy_is_charged_again_only_after_a_multipart_upload_id() {
    let blob = blob();
    let new = item(&blob, "a");
    assert!(new.charged());
    let row = |upload: Option<&str>| ("a".into(), vec![0; 32], 1, false, upload.map(Into::into));
    let mut small = item(&blob, "a");
    check_journal(&mut small, Some(row(None))).unwrap();
    assert!(small.journaled && !small.charged());
    let mut multipart = item(&blob, "a");
    check_journal(&mut multipart, Some(row(Some("known-upload-id")))).unwrap();
    assert!(multipart.charged());
    let mut pending = item(&blob, "a");
    assert!(check_journal(&mut pending, Some(row(Some(MULTIPART_PENDING)))).is_err());
}
