use super::{Lease, RANGE_BYTES, unsigned_reason};
use crate::attachment::{Download, refusal::LEASE_MISMATCH};
use checklist_domain::identity::Digest;
use serde_json::{Map, Value, json};
use uuid::Uuid;

fn call(representation: &str, version: Option<i64>) -> Download {
    Download {
        project: "project".into(),
        attachment: "attachment".into(),
        representation: representation.into(),
        version,
        whole: false,
    }
}

fn data(range: (u64, u64), size: u64) -> Value {
    json!({"id":"attachment","project_id":"project","representation":"original",
        "object_id":Uuid::new_v4(),"object_version":1,"size":size,"offset":range.0,
        "length":range.1,"sha256":Digest::hash(b"x"),
        "transfer":{"headers":{"range":"bytes=0-0","x-checklist-grant":"secret-grant"}}})
}

fn refusal(data: &Value, call: &Download) -> Value {
    let refusal = Lease::parse(data, call).err().expect("lease refused");
    assert_eq!(refusal.code, LEASE_MISMATCH);
    refusal.details
}

#[test]
fn full_length_range_without_version_parses_for_original_and_preview() {
    let lease = data((0, 5247), 5247);
    for representation in ["original", "preview"] {
        assert!(Lease::parse(&lease, &call(representation, None)).is_ok());
    }
    assert!(Lease::parse(&lease, &call("original", Some(1))).is_ok());
}

#[test]
fn each_request_check_names_its_field_and_values() {
    let lease = data((0, 10), 10);
    let version = refusal(&lease, &call("original", Some(2)));
    assert_eq!(
        version,
        json!({"check":"request","field":"object_version","expected":2,"got":1})
    );
    let mut preview = lease.clone();
    preview["representation"] = json!("preview");
    let fallback = refusal(&preview, &call("original", None));
    assert_eq!(
        (fallback["field"].clone(), fallback["got"].clone()),
        (json!("representation"), json!("preview"))
    );
    let mut foreign = lease.clone();
    foreign["project_id"] = json!("other");
    assert_eq!(
        refusal(&foreign, &call("original", None))["field"],
        "project_id"
    );
    let mut nil = lease;
    nil["object_id"] = json!(Uuid::nil());
    assert_eq!(refusal(&nil, &call("original", None))["problem"], "nil");
}

#[test]
fn bounds_name_the_exceeded_limit() {
    let over = refusal(
        &data((0, RANGE_BYTES + 1), RANGE_BYTES + 2),
        &call("original", None),
    );
    assert_eq!(
        over,
        json!({"check":"bounds","field":"length",
        "expected":{"max":RANGE_BYTES},"got":RANGE_BYTES + 1})
    );
    let past = refusal(&data((11, 0), 10), &call("original", None));
    assert_eq!(
        (past["field"].clone(), past["got"].clone()),
        (json!("offset"), json!(11))
    );
    let empty = refusal(&data((0, 0), 10), &call("original", None));
    assert_eq!(empty["expected"], json!({"min":1}));
}

#[test]
fn a_later_lease_names_the_first_differing_object_field() {
    let first = data((0, 10), 10);
    let mut other = first.clone();
    other["sha256"] = json!(Digest::hash(b"y"));
    let (first, other) = (
        Lease::parse(&first, &call("original", None)).unwrap(),
        Lease::parse(&other, &call("original", None)).unwrap(),
    );
    assert!(first.check_same_object(&first).is_ok());
    let details = first.check_same_object(&other).err().unwrap().details;
    assert_eq!(
        (details["check"].clone(), details["field"].clone()),
        (json!("same_object"), json!("sha256"))
    );
}

#[test]
fn header_mismatch_reports_names_and_range_but_never_the_grant() {
    let lease = Lease::parse(&data((0, 10), 10), &call("original", None)).unwrap();
    let mut fields = Map::new();
    fields.insert("range".into(), json!("bytes=0-3"));
    fields.insert("x-checklist-grant".into(), json!("secret-grant"));
    let details = lease
        .check_headers(&fields, true, "bytes=0-9")
        .err()
        .unwrap()
        .details;
    assert_eq!(details["field"], "transfer.headers");
    assert_eq!(details["expected"]["range"], "bytes=0-9");
    assert_eq!(details["got"]["range"], "bytes=0-3");
    assert!(!details.to_string().contains("secret-grant"));
}

#[test]
fn an_unsigned_lease_names_the_service_reason() {
    let mut lease = data((0, 1), 1);
    assert!(unsigned_reason(&lease).is_ok());
    lease["transfer_unavailable"] = json!({"reason":"read_hold_closed"});
    let refused = unsigned_reason(&lease).unwrap_err();
    assert_eq!(refused.code, LEASE_MISMATCH);
    assert_eq!(
        refused.details,
        json!({"check":"transfer","field":"transfer","problem":"read_hold_closed"})
    );
}
