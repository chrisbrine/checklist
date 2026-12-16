use super::*;

const BASE: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
const DELTA: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);

fn live(id: u128, size: i64, digest: u8) -> LiveObject {
    LiveObject {
        id: Uuid::from_u128(id),
        bucket: "checklist-managed".into(),
        key: format!("objects/{id}"),
        size,
        sha256: vec![digest; 32],
    }
}

fn sealed(object: &LiveObject, delta: Uuid) -> ManifestObject {
    let proof = object.proof().unwrap();
    ManifestObject {
        id: object.id,
        source: Locator::new(&object.bucket, &object.key).unwrap(),
        backup: StoredObject {
            locator: Locator::new(
                "recovery",
                &format!("system/backups/{delta}/managed/{}", object.id),
            )
            .unwrap(),
            proof,
        },
    }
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
    let parsed = parse_manifest(&bytes, DELTA, BASE).unwrap();
    assert_eq!(
        parsed.iter().map(|o| o.id).collect::<Vec<_>>(),
        [objects[0].id, objects[1].id]
    );
    assert_eq!(parsed[1].backup.proof.bytes, 5);
    let other = Uuid::from_u128(3);
    assert!(
        parse_manifest(&bytes, other, BASE).is_err(),
        "another delta"
    );
    assert!(
        parse_manifest(&bytes, DELTA, other).is_err(),
        "another base"
    );
}

#[test]
fn manifest_refuses_a_row_outside_its_delta_or_a_wrong_count() {
    let object = live(1, 3, 7);
    let foreign = encode_manifest(DELTA, &request(), &[sealed(&object, BASE)]).unwrap();
    assert!(
        parse_manifest(&foreign, DELTA, BASE).is_err(),
        "row under another directory"
    );
    let mut short = encode_manifest(DELTA, &request(), &[sealed(&object, DELTA)]).unwrap();
    let header_end = short.iter().position(|b| *b == b'\n').unwrap();
    short.truncate(header_end + 1);
    assert!(
        parse_manifest(&short, DELTA, BASE).is_err(),
        "header counts one row, none follow"
    );
    assert!(
        parse_manifest(b"{}\n", DELTA, BASE).is_err(),
        "not a delta header"
    );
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
