use crate::base::settings::{Settings, read_protected_file};
use checklist_domain::identity::{Digest, Origin};
use checklist_store_core::Identity;
use reqwest::Url;
use serde::Deserialize;
use uuid::Uuid;

const RECEIPT_BYTES: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema: String,
    outcome: String,
    profile_sha256: Digest,
    transfer_origin: String,
    server_id: Uuid,
    store_incarnation: Uuid,
    s3_endpoint: String,
    s3_region: String,
    s3_bucket: String,
    s3_export_bucket: String,
}

/// The deployment controller provisions the receipt only after the exact Caddy/edge/Garage
/// profile passes the transfer qualification in `docs/server/objects.md#serving-path`.
/// It supplies the independently verified current profile digest at launch. The profile must
/// stay pinned for this process lifetime, including the effective component builds and configs.
pub(super) fn qualified_origin(
    settings: &Settings,
    identity: Identity,
    endpoint: &Url,
) -> Option<Origin> {
    let path = settings.transfer_qualification_file.as_deref()?;
    let receipt = read_protected_file(path, RECEIPT_BYTES)?;
    matched_origin(settings, identity, endpoint, &receipt)
}

fn matched_origin(
    settings: &Settings,
    identity: Identity,
    endpoint: &Url,
    bytes: &[u8],
) -> Option<Origin> {
    let profile = settings.transfer_profile_sha256.as_deref()?;
    let origin = Origin::parse(settings.transfer_origin.as_deref()?).ok()?;
    let receipt: Receipt = serde_json::from_slice(bytes).ok()?;
    let header_ok = receipt.schema == "checklist-transfer-qualification/1"
        && receipt.outcome == "passed"
        && receipt.profile_sha256.to_string() == profile
        && receipt.transfer_origin == origin.as_str();
    (header_ok && matches_backend(&receipt, settings, identity, endpoint)).then_some(origin)
}

fn matches_backend(
    receipt: &Receipt,
    settings: &Settings,
    identity: Identity,
    endpoint: &Url,
) -> bool {
    receipt.server_id == identity.server_id
        && receipt.store_incarnation == identity.incarnation
        && receipt.s3_endpoint == endpoint.as_str().trim_end_matches('/')
        && receipt.s3_region == settings.s3_region
        && receipt.s3_bucket == settings.s3_bucket
        && receipt.s3_export_bucket == settings.s3_export_bucket
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{fs, os::unix::fs::PermissionsExt};

    const OBJECTS: &str = "https://objects.test:9443";
    const GARAGE: &str = "http://127.0.0.1:3900";

    fn fixture() -> (Settings, Identity, Value) {
        let profile = Digest::hash(b"deployed fixture profile");
        let settings = serde_json::from_value(json!({
            "transfer_origin": OBJECTS,
            "transfer_profile_sha256": profile,
            "s3_endpoint": GARAGE,
        }))
        .unwrap();
        let identity = Identity {
            server_id: Uuid::from_u128(1),
            incarnation: Uuid::from_u128(2),
        };
        let receipt = json!({
            "schema": "checklist-transfer-qualification/1",
            "outcome": "passed",
            "profile_sha256": profile,
            "transfer_origin": OBJECTS,
            "server_id": identity.server_id,
            "store_incarnation": identity.incarnation,
            "s3_endpoint": GARAGE,
            "s3_region": "us-east-1",
            "s3_bucket": "checklist-managed",
            "s3_export_bucket": "checklist-exports",
        });
        (settings, identity, receipt)
    }

    #[test]
    fn passing_receipt_binds_exact_origin_store_and_backend() {
        let (settings, identity, receipt) = fixture();
        let endpoint = settings.object_url().unwrap();
        let origin = matched_origin(
            &settings,
            identity,
            &endpoint,
            receipt.to_string().as_bytes(),
        );
        assert_eq!(origin.as_ref().map(Origin::as_str), Some(OBJECTS));
    }

    #[test]
    fn denies_each_missing_or_mismatched_receipt_field() {
        let (settings, identity, receipt) = fixture();
        let endpoint = settings.object_url().unwrap();
        for (field, replacement) in [
            ("schema", json!("checklist-transfer-qualification/2")),
            ("outcome", json!("failed")),
            ("profile_sha256", json!(Digest::hash(b"changed profile"))),
            ("transfer_origin", json!("https://objects.test")),
            ("server_id", json!(Uuid::from_u128(3))),
            ("store_incarnation", json!(Uuid::from_u128(3))),
            ("s3_endpoint", json!("http://127.0.0.1:3901")),
            ("s3_region", json!("us-east-2")),
            ("s3_bucket", json!("other-managed")),
            ("s3_export_bucket", json!("other-exports")),
        ] {
            assert_field_denied(&settings, identity, &endpoint, &receipt, field, replacement);
        }
    }

    fn assert_field_denied(
        settings: &Settings,
        identity: Identity,
        endpoint: &Url,
        receipt: &Value,
        field: &str,
        replacement: Value,
    ) {
        let mut modified = receipt.clone();
        modified[field] = replacement;
        let present = modified.to_string();
        modified.as_object_mut().unwrap().remove(field);
        let absent = modified.to_string();
        assert!(
            matched_origin(settings, identity, endpoint, present.as_bytes()).is_none(),
            "{field}"
        );
        assert!(
            matched_origin(settings, identity, endpoint, absent.as_bytes()).is_none(),
            "{field}"
        );
    }

    #[test]
    fn configured_origin_requires_a_pinned_profile_and_positive_receipt() {
        let (mut settings, identity, receipt) = fixture();
        let endpoint = settings.object_url().unwrap();
        assert!(qualified_origin(&settings, identity, &endpoint).is_none());
        settings.transfer_profile_sha256 = None;
        assert!(
            matched_origin(
                &settings,
                identity,
                &endpoint,
                receipt.to_string().as_bytes()
            )
            .is_none()
        );
    }

    #[test]
    fn rejects_noncanonical_or_non_https_origins_even_with_matching_receipts() {
        let (mut settings, identity, mut receipt) = fixture();
        let endpoint = settings.object_url().unwrap();
        for origin in [
            "http://objects.test:9443",
            "https://objects.test:9443/",
            "https://objects.test:9443?proof=passed",
        ] {
            settings.transfer_origin = Some(origin.to_owned());
            receipt["transfer_origin"] = json!(origin);
            assert!(
                matched_origin(
                    &settings,
                    identity,
                    &endpoint,
                    receipt.to_string().as_bytes()
                )
                .is_none()
            );
        }
    }

    #[test]
    fn rejects_extra_duplicate_and_malformed_receipt_fields() {
        let (settings, identity, receipt) = fixture();
        let endpoint = settings.object_url().unwrap();
        let body = receipt.to_string();
        for evidence in [
            format!("{{\"extra\":0,{}", &body[1..]),
            format!("{{\"outcome\":\"passed\",{}", &body[1..]),
            body[..body.len() - 1].to_owned(),
        ] {
            assert!(matched_origin(&settings, identity, &endpoint, evidence.as_bytes()).is_none());
        }
    }

    #[test]
    fn rejects_evidence_the_service_user_can_replace() {
        let (settings, identity, receipt) = fixture();
        let endpoint = settings.object_url().unwrap();
        let path = std::env::temp_dir().join(format!("checklist-untrusted-{}", Uuid::new_v4()));
        fs::write(&path, receipt.to_string()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let mut configured = settings;
        configured.transfer_qualification_file = Some(path.clone());
        let result = qualified_origin(&configured, identity, &endpoint);
        fs::remove_file(path).unwrap();
        assert!(result.is_none());
    }
}
