use super::{names_build, validate_external_scope};
use checklist_domain::identity::Digest;
use serde_json::json;

#[test]
fn only_complete_build_identifiers_qualify() {
    for description in [
        "Build v1.2. Verified.",
        "[v1.2]",
        "v1.2",
        "Build: v1.2, passed",
        "v1.2... passed",
    ] {
        assert!(names_build(description, "v1.2"), "{description}");
    }
    for description in [
        "Build v1.20",
        "Build v1.2.3",
        "pre-v1.2",
        "v1.2_release",
        "v1.2/other",
        "v1.2+build.4",
        "v1.2..next",
        "prefix::v1.2",
    ] {
        assert!(!names_build(description, "v1.2"), "{description}");
    }
}

#[test]
fn external_scope_validator_requires_verified_host_scope_and_clean_path() {
    let fp = Digest::hash(b"ws-root");
    let sha = Digest::hash(b"artifact").to_string();
    let good = json!({
        "workspace_reference": {
            "verified_host_scope": true, "workspace_id": "ws-1",
            "root_fingerprint": fp, "relative_path": "dist/build.bin"
        }
    });
    assert_eq!(validate_external_scope(&good, "att-1", &sha).unwrap().0, "ws-1");
    for bad in [
        json!({"workspace_reference": {"verified_host_scope": false, "workspace_id": "ws-1", "root_fingerprint": fp, "relative_path": "dist/build.bin"}}),
        json!({"workspace_reference": {"verified_host_scope": true, "workspace_id": "ws-1", "root_fingerprint": fp, "relative_path": "../escape.bin"}}),
        json!({"workspace_reference": {"verified_host_scope": true, "workspace_id": "ws-1", "root_fingerprint": fp, "relative_path": ".git/config"}}),
        json!({"inspection_status": "changed", "workspace_reference": {"verified_host_scope": true, "workspace_id": "ws-1", "root_fingerprint": fp, "relative_path": "dist/build.bin"}}),
    ] {
        assert!(validate_external_scope(&bad, "att-1", &sha).is_err());
    }
}
