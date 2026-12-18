use super::*;

fn sample(size: u64, rel: &str) -> Value {
    let (sha, fp) = (Digest::hash(b"large-artifact"), Digest::hash(b"workspace-root"));
    let proof = Digest::hash(format!("checklist-extref-v1\0ws-1\0{fp}\0{rel}\0{size}\0{sha}").as_bytes());
    json!({
        "mode": "external_reference", "task_id": "CL-607", "name": "build.bin",
        "expected_sha256": sha, "description": "512 MiB build output",
        "source": {
            "kind": "workspace_reference", "relative_path": rel, "size": size, "sha256": sha,
            "workspace_id": "ws-1", "root_fingerprint": fp, "observed_at": "2026-12-17T00:00:00Z",
            "evidence_class": null, "proof_digest": proof,
        }
    })
}

#[test]
fn external_reference_accepts_over_500_mib_and_rejects_escaped_or_tampered_inputs() {
    let big = 512 * 1024 * 1024_u64;
    assert_eq!(Add::parse(sample(big, "dist/build.bin")).unwrap().source.size, big);
    for bad in ["../secret.txt", "/etc/passwd", ".git/config"] {
        assert_eq!(Add::parse(sample(big, bad)).err().unwrap().code, "SOURCE_PATH_OUTSIDE_SCOPE");
    }
    let mut wrong_sha = sample(big, "dist/build.bin");
    wrong_sha["expected_sha256"] = json!(Digest::hash(b"different"));
    assert_eq!(Add::parse(wrong_sha).err().unwrap().code, "SOURCE_CHANGED");
    let mut bad_proof = sample(big, "dist/build.bin");
    bad_proof["source"]["proof_digest"] = json!(Digest::hash(b"forged"));
    assert_eq!(Add::parse(bad_proof).err().unwrap().code, "INVALID_INPUT");
    assert_eq!(select_range(big, Some(1024), Some(4096)), Some((1024, 4096)));
    assert_eq!(select_range(big, Some(0), Some(MAX_READ_RANGE + 1)), None);
}
