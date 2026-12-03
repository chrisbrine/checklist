use checklist_domain::project_transfer::{is_digest, sha256};
use serde_json::Value;
use std::{
    env,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

const ARTIFACT_BYTES: u64 = 8 * 1024 * 1024;

fn bounded_read(path: &Path, limit: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    File::open(path)
        .unwrap_or_else(|_| panic!("missing Swift reference file {}", path.display()))
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .expect("read Swift reference file");
    assert!(
        bytes.len() as u64 <= limit,
        "oversized Swift reference file {}",
        path.display()
    );
    bytes
}

/// The Linux service leg can run alone. The comparison invocation supplies a
/// candidate-bound, sanitized Mac receipt and fails if a required file is absent.
pub fn read(file: &str) -> Option<Value> {
    let Some(directory) = env::var_os("CHECKLIST_3I_REFERENCE_DIR") else {
        assert!(
            env::var_os("CHECKLIST_3I_REQUIRE_REFERENCE").is_none(),
            "3I promotion requires the paired Swift comparison artifacts"
        );
        return None;
    };
    let directory = PathBuf::from(directory);
    let candidate = env::var("CHECKLIST_3I_CANDIDATE").expect("exact 3I candidate identifier");
    assert!(
        is_digest(&candidate),
        "3I candidate must be a SHA-256 digest"
    );
    let manifest: Value =
        serde_json::from_slice(&bounded_read(&directory.join("manifest.json"), 64 * 1024))
            .expect("JSON Swift receipt manifest");
    assert_eq!(
        manifest["candidate"], candidate,
        "different Rust and Swift candidates"
    );
    if matches!(file, "3A-result.json" | "catalog.json") {
        assert!(
            manifest["target"]
                .as_str()
                .is_some_and(|target| target.ends_with("-apple-darwin")),
            "paired reference must identify its macOS target"
        );
        for field in ["xctest_sha256", "test_sources_sha256"] {
            assert!(
                manifest[field].as_str().is_some_and(is_digest),
                "Swift manifest missing {field}"
            );
        }
    }
    let receipt_path = directory.join(file);
    let bytes = bounded_read(&receipt_path, ARTIFACT_BYTES);
    assert_eq!(
        manifest["artifacts"][file],
        sha256(&bytes),
        "Swift receipt content digest"
    );
    Some(serde_json::from_slice(&bytes).expect("JSON Swift reference output"))
}

/// An assembled case with a Swift equivalent must use the observed Swift
/// values when pairing is selected. A checked-in fixture supports Linux-only runs.
pub fn paired(name: &str) -> Option<Value> {
    read("3A-result.json").map(|reference| {
        let case = reference
            .get(name)
            .filter(|value| value.as_object().is_some_and(|fields| !fields.is_empty()))
            .unwrap_or_else(|| panic!("candidate is missing Swift case {name}"));
        println!("3I compared Swift case {name}");
        case.clone()
    })
}

pub fn fixture(name: &str, fallback: &str) -> Value {
    paired(name)
        .unwrap_or_else(|| serde_json::from_str(fallback).expect("checked-in paired fixture"))
}

pub fn swift_catalog() -> Option<Value> {
    read("catalog.json").map(|receipt| {
        let candidate = env::var("CHECKLIST_3I_CANDIDATE").expect("catalog candidate");
        assert_eq!(
            receipt["candidate"], candidate,
            "Swift shim capture candidate"
        );
        assert_eq!(
            receipt["transport"], "swift-mcp-bridge-in-process",
            "catalog must come from the legacy Swift Bridge"
        );
        let states = receipt["states"]
            .as_object()
            .expect("recorded Swift catalog states");
        for state in ["disconnected", "setup", "enrolled", "reviewer"] {
            let capture = states
                .get(state)
                .unwrap_or_else(|| panic!("Swift shim did not capture {state}"));
            assert_eq!(
                capture["connection_state"], state,
                "verified Swift shim state"
            );
            assert!(
                capture["tools_list"]["result"]["tools"].is_array(),
                "{state} Swift tools/list reply"
            );
        }
        receipt["states"].clone()
    })
}
