use super::manifest::*;
use super::*;

const BASE: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
const DELTA: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);
const RECOVERY_BUCKET: &str = "checklist-recovery";

fn live(id: u128, size: i64, digest: u8) -> LiveObject {
    LiveObject {
        id: Uuid::from_u128(id),
        bucket: "checklist-managed".into(),
        key: Some(format!("objects/{id}")),
        size,
        sha256: vec![digest; 32],
        unsupported: false,
    }
}

fn sealed_in_bucket(object: &LiveObject, bucket: &str, delta: Uuid) -> ManifestObject {
    let proof = object.proof().unwrap();
    ManifestObject {
        id: object.id,
        source: Locator::new(&object.bucket, object.key.as_deref().unwrap()).unwrap(),
        backup: StoredObject {
            locator: Locator::new(
                bucket,
                &format!("system/backups/{delta}/managed/{}", object.id),
            )
            .unwrap(),
            proof,
        },
    }
}

fn sealed(object: &LiveObject, delta: Uuid) -> ManifestObject {
    sealed_in_bucket(object, RECOVERY_BUCKET, delta)
}

fn request() -> DeltaRequest {
    DeltaRequest {
        base: BASE,
        prior: vec![],
    }
}

#[test]
fn manifest_round_trips_and_binds_its_delta_and_base() {
    let objects = [live(1, 3, 7), live(2, 5, 9)];
    let rows: Vec<_> = objects.iter().map(|o| sealed(o, DELTA)).collect();
    let bytes = encode_manifest(DELTA, &request(), &rows).unwrap();
    let parsed = parse_manifest(&bytes, DELTA, BASE, RECOVERY_BUCKET).unwrap();
    assert_eq!(
        parsed.iter().map(|o| o.id).collect::<Vec<_>>(),
        [objects[0].id, objects[1].id]
    );
    assert_eq!(parsed[1].backup.proof.bytes, 5);
    let other = Uuid::from_u128(3);
    assert!(
        parse_manifest(&bytes, other, BASE, RECOVERY_BUCKET).is_err(),
        "another delta"
    );
    assert!(
        parse_manifest(&bytes, DELTA, other, RECOVERY_BUCKET).is_err(),
        "another base"
    );
    assert!(
        parse_manifest(&bytes, DELTA, BASE, "other-bucket").is_err(),
        "another recovery bucket"
    );
}

#[test]
fn manifest_refuses_a_row_outside_its_delta_or_a_wrong_count() {
    let object = live(1, 3, 7);
    let foreign = encode_manifest(DELTA, &request(), &[sealed(&object, BASE)]).unwrap();
    assert!(
        parse_manifest(&foreign, DELTA, BASE, RECOVERY_BUCKET).is_err(),
        "row under another directory"
    );
    let wrong_bucket = encode_manifest(
        DELTA,
        &request(),
        &[sealed_in_bucket(&object, "other", DELTA)],
    )
    .unwrap();
    assert!(
        parse_manifest(&wrong_bucket, DELTA, BASE, RECOVERY_BUCKET).is_err(),
        "row under another bucket"
    );
    let mut short = encode_manifest(DELTA, &request(), &[sealed(&object, DELTA)]).unwrap();
    let header_end = short.iter().position(|b| *b == b'\n').unwrap();
    short.truncate(header_end + 1);
    assert!(
        parse_manifest(&short, DELTA, BASE, RECOVERY_BUCKET).is_err(),
        "header counts one row, none follow"
    );
    assert!(
        parse_manifest(b"{}\n", DELTA, BASE, RECOVERY_BUCKET).is_err(),
        "not a delta header"
    );
}

#[test]
fn manifest_verifies_logical_bytes_ordering_uniqueness_and_size_cap() {
    let first = sealed(&live(1, 3, 7), DELTA);
    let second = sealed(&live(2, 5, 9), DELTA);
    let bytes = encode_manifest(DELTA, &request(), &[first, second]).unwrap();
    let mut lines = bytes.splitn(2, |b| *b == b'\n');
    let mut header: DeltaHeader = serde_json::from_slice(lines.next().unwrap()).unwrap();
    header.logical_bytes += 1;
    let mut bad_bytes = serde_json::to_vec(&header).unwrap();
    bad_bytes.push(b'\n');
    bad_bytes.extend_from_slice(lines.next().unwrap());
    assert!(
        parse_manifest(&bad_bytes, DELTA, BASE, RECOVERY_BUCKET).is_err(),
        "mismatched logical_bytes"
    );

    let duplicate = encode_manifest(
        DELTA,
        &request(),
        &[sealed(&live(1, 3, 7), DELTA), sealed(&live(1, 3, 7), DELTA)],
    )
    .unwrap();
    assert!(
        parse_manifest(&duplicate, DELTA, BASE, RECOVERY_BUCKET).is_err(),
        "duplicate object id"
    );

    let unordered = encode_manifest(
        DELTA,
        &request(),
        &[sealed(&live(2, 5, 9), DELTA), sealed(&live(1, 3, 7), DELTA)],
    )
    .unwrap();
    assert!(
        parse_manifest(&unordered, DELTA, BASE, RECOVERY_BUCKET).is_err(),
        "descending object ids"
    );

    let oversized = vec![b' '; MAX_DELTA_MANIFEST as usize + 1];
    assert!(matches!(
        verify_prior_manifest(&oversized, [0; 32], DELTA, BASE, RECOVERY_BUCKET),
        Err(Error::Unproved)
    ));
}

#[test]
fn an_object_is_covered_only_by_the_same_size_and_digest() {
    let object = live(1, 3, 7);
    let mut covered = HashMap::new();
    assert!(!is_covered(&covered, &object));
    covered.insert(object.id, object.proof().unwrap());
    assert!(is_covered(&covered, &object));
    assert!(!is_covered(&covered, &live(1, 4, 7)), "size changed");
    assert!(!is_covered(&covered, &live(1, 3, 8)), "digest changed");
    assert!(!is_covered(&covered, &live(2, 3, 7)), "another object");
}

#[test]
fn a_live_row_with_a_malformed_digest_is_unproved() {
    let mut object = live(1, 3, 7);
    object.sha256.pop();
    assert!(matches!(object.proof(), Err(Error::Unproved)));
    assert!(matches!(live(1, -1, 7).proof(), Err(Error::Unproved)));
}

#[test]
fn encode_manifest_to_streams_exact_bytes() {
    let rows = [sealed(&live(1, 3, 7), DELTA), sealed(&live(2, 5, 9), DELTA)];
    let expected = encode_manifest(DELTA, &request(), &rows).unwrap();
    let mut streamed = Vec::new();
    let written = encode_manifest_to(DELTA, &request(), &rows, &mut streamed).unwrap();
    assert_eq!(written, expected.len() as u64);
    assert_eq!(streamed, expected);
}
