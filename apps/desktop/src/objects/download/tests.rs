use super::*;
#[test]
fn exact_selection_rejects_query_ambiguity_and_changed_content() {
    let hash = "a".repeat(64);
    let query = format!("object_version=2&sha256={hash}&download=1");
    let parse = |q: &str| {
        Target::parse(
            &Url::parse(&format!("https://example.org/?{q}")).unwrap(),
            "p1_78",
        )
    };
    for invalid in [
        query.replace("=2", "=0"),
        query.replace("=2", "=02"),
        query.replace("&download=1", ""),
        format!("{query}&download=1"),
        query.replace(&hash, "bad"),
    ] {
        assert!(parse(&invalid).is_err());
    }
    let target = parse(&query).unwrap();
    assert_eq!(target.project, "x");
    let mut file = json!({"object_version":2,"sha256":hash,"size":4});
    target.check(&file).unwrap();
    file["object_version"] = json!(1);
    assert!(target.check(&file).is_err());
    file["object_version"] = json!(2);
    file["sha256"] = json!("b".repeat(64));
    assert!(target.check(&file).is_err());
}
const HOLD: &str = "50c51bb2-7566-4faf-a901-f54fbd545ad3";
const REFERENCE: &str = "dba02ff2-02cd-4f9f-ac3b-04098019c7a5";

fn media_fixture() -> (Target, Value, Value) {
    let target = Target {
        project: "example".into(),
        version: 2,
        digest: Digest::hash(b"test").to_string(),
    };
    let lease = json!({"lease_id":HOLD,"reference_id":REFERENCE,"expires_at":"expiry",
            "attachment":{"id":REFERENCE,"size":4,"object_version":2,"sha256":target.digest},
            "transfer":{"expires_at":"expiry"}});
    let receipt = json!({"lease_id":HOLD,"closed":true,"state":"released"});
    (target, lease, receipt)
}

async fn run_media(
    lease: Value,
    receipt: Value,
    bad_transfer: bool,
    expected_gets: usize,
) -> Result<Value> {
    let (target, _, _) = media_fixture();
    let mut gets = 0;
    let mut closes = 0;
    let result = target
        .consume_media(
            REFERENCE,
            lease,
            async |full| {
                gets += 1;
                let bytes = if bad_transfer { b"oops" } else { b"test" };
                crate::objects::verify_bytes(full, None, bytes)?;
                Ok(crate::objects::payload(200, "text/plain", bytes))
            },
            async |path, body| {
                closes += 1;
                assert_eq!(path, "/v1/commands/media_example_read_release");
                assert_eq!(body, &json!({"project_id":"example","lease_id":HOLD}));
                Ok(receipt)
            },
        )
        .await;
    assert_eq!((gets, closes), (expected_gets, 1));
    result
}

#[tokio::test]
async fn media_releases_after_download_or_failed_transfer() {
    let (_, lease, mut receipt) = media_fixture();
    let data = run_media(lease.clone(), receipt.clone(), false, 1)
        .await
        .unwrap();
    assert_eq!(data["bytes_base64"], "dGVzdA==");
    assert!(
        run_media(lease.clone(), receipt.clone(), true, 1)
            .await
            .is_err()
    );
    // A closed hold can remain active while an admitted transfer drains.
    receipt["state"] = json!("active");
    run_media(lease, receipt, false, 1).await.unwrap();
}

#[tokio::test]
async fn media_releases_without_get_on_digest_or_selection_mismatch() {
    let (_, lease, receipt) = media_fixture();
    for (field, wrong) in [
        ("sha256", json!("0".repeat(64))),
        ("object_version", json!(3)),
        ("id", json!(HOLD)),
    ] {
        let mut changed = lease.clone();
        changed["attachment"][field] = wrong;
        assert!(run_media(changed, receipt.clone(), false, 0).await.is_err());
    }
}

#[tokio::test]
async fn media_withholds_verified_bytes_without_matching_closed_receipt() {
    let (_, lease, receipt) = media_fixture();
    for (field, wrong) in [
        ("lease_id", json!(REFERENCE)),
        ("closed", json!(false)),
        ("closed", Value::Null),
        ("state", json!("unknown")),
    ] {
        let mut changed = receipt.clone();
        changed[field] = wrong;
        assert!(run_media(lease.clone(), changed, false, 1).await.is_err());
    }
}

#[tokio::test]
async fn preview_releases_exact_hold_once_on_success_or_error() {
    for fail in ["none", "transfer", "release", "receipt"] {
        let mut closes = 0;
        let result = Target::consume_attachment(
            json!({"read_hold_id":HOLD}),
            async |_| {
                ensure!(fail != "transfer", "digest mismatch");
                Ok(json!({"status":200}))
            },
            async |args| {
                closes += 1;
                assert_eq!(args, json!({"read_hold_id":HOLD}));
                ensure!(fail != "release", "offline");
                Ok(json!({"read_hold_id":if fail=="receipt" {REFERENCE} else {HOLD}}))
            },
        )
        .await;
        assert_eq!(closes, 1);
        assert_eq!(result.is_ok(), fail == "none");
    }
}
