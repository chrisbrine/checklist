use crate::assets::Assets;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use wry::http::Request;

fn bundle() -> PathBuf {
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    let mut entries = Vec::new();
    for (name, mime) in [
        ("index.html", "text/html; charset=utf-8"),
        (
            "manifest.webmanifest",
            "application/manifest+json; charset=utf-8",
        ),
        ("style.css", "text/css; charset=utf-8"),
        ("checklist_web_core_bg.wasm", "application/wasm"),
        ("main.js", "text/javascript; charset=utf-8"),
        ("host.js", "text/javascript; charset=utf-8"),
        ("checklist_web_core.js", "text/javascript; charset=utf-8"),
        ("desktop-adapter.js", "text/javascript; charset=utf-8"),
    ] {
        fs::write(dir.join(name), name).unwrap();
        entries.push(json!({"path":name,"media_type":mime,"bytes":name.len(),"sha256":Digest::hash(name.as_bytes())}));
    }
    fs::write(
        dir.join("asset-manifest.json"),
        json!({"schema_version":1,"files":entries}).to_string(),
    )
    .unwrap();
    dir
}

fn pinned(dir: &Path) -> anyhow::Result<Assets> {
    let digest = Digest::hash(&fs::read(dir.join("asset-manifest.json"))?).to_string();
    Assets::load(dir, Some(&digest))
}

#[test]
fn trusted_pin_covers_the_raw_manifest() {
    let dir = bundle();
    let assets = pinned(&dir).unwrap();
    assert!(Assets::load(&dir, None).is_err());
    assert!(Assets::load(&dir, Some(&"0".repeat(64))).is_err());
    let file = dir.join("asset-manifest.json");
    let mut raw = fs::read(&file).unwrap();
    raw.push(b' ');
    fs::write(file, raw).unwrap();
    assert!(Assets::load(&dir, Some(&assets.digest)).is_err());
    assert!(pinned(&dir).is_ok());
}

fn corrupt(dir: &Path, change: impl FnOnce(&mut Value)) {
    let file = dir.join("asset-manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    change(&mut manifest["files"]);
    fs::write(file, manifest.to_string()).unwrap();
    assert!(pinned(dir).is_err());
}

#[test]
fn every_byte_is_checked_before_serving() {
    let dir = bundle();
    let assets = pinned(&dir).unwrap();
    assert!(Assets::load(&dir, Some(&assets.digest)).is_ok());
    assert!(Assets::load(&dir, Some("incorrect")).is_err());
    fs::write(dir.join("main.js"), "evil.js").unwrap();
    assert!(pinned(&dir).is_err());
    let request = Request::get("checklist-app://localhost/main.js")
        .body(vec![])
        .unwrap();
    let response = assets.serve(&request);
    assert_eq!(response.body().as_ref(), b"main.js");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        response.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    assert!(
        response.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-src 'none'")
    );
}

#[test]
fn rejects_extra_missing_and_repeated_files() {
    let dir = bundle();
    fs::write(dir.join("extra.js"), "unexpected").unwrap();
    assert!(pinned(&dir).is_err());
    let dir = bundle();
    fs::rename(dir.join("style.css"), dir.with_extension("css")).unwrap();
    assert!(pinned(&dir).is_err());
    corrupt(&bundle(), |v| v[1] = v[0].clone());
}

#[test]
fn rejects_noncanonical_names_lengths_and_mime() {
    corrupt(&bundle(), |v| v[0]["bytes"] = json!(999));
    corrupt(&bundle(), |v| v[0]["path"] = json!("../index.html"));
    corrupt(&bundle(), |v| {
        v[0]["media_type"] = json!("application/octet-stream")
    });
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_even_to_identical_bytes() {
    let dir = bundle();
    let link = dir.with_extension("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert!(pinned(&link).is_err());
    let original = dir.join("host.js");
    let target = dir.with_extension("js");
    fs::rename(&original, &target).unwrap();
    std::os::unix::fs::symlink(target, original).unwrap();
    assert!(pinned(&dir).is_err());
}

#[test]
fn refuses_remote_traversal_query_and_non_get() {
    let assets = pinned(&bundle()).unwrap();
    for uri in [
        "https://localhost/main.js",
        "checklist-app://remote/main.js",
        "checklist-app://localhost/main.js?raw",
        "checklist-app://localhost/%2e%2e/main.js",
        "checklist-app://localhost/asset-manifest.json",
        "checklist-app://localhost:443/index.html",
    ] {
        let req = Request::get(uri).body(vec![]).unwrap();
        assert_eq!(assets.serve(&req).status(), 404);
    }
    let req = Request::post("checklist-app://localhost/index.html")
        .body(vec![])
        .unwrap();
    assert_eq!(assets.serve(&req).status(), 404);
}
