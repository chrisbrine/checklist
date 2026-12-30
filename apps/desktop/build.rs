//! Compile the minimal Swift bridge into the Mach-O executable. No helper process,
//! dynamic plug-in, network signer, or copy of the SwiftUI application.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(checklist_mac_bundle)");
    if env::var_os("CARGO_FEATURE_MAC_BUNDLE").is_none()
        || env::var("CARGO_CFG_TARGET_OS").unwrap() != "macos"
    {
        return;
    }
    println!("cargo:rustc-cfg=checklist_mac_bundle");
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        _ => panic!("unsupported Mac architecture"),
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("ChecklistBridge.o");
    let mut swift = Command::new("xcrun");
    swift.args([
        "swiftc",
        "-target",
        &format!("{arch}-apple-macosx14.0"),
        "-swift-version",
        "6",
        "-warnings-as-errors",
        "-O",
        "-parse-as-library",
        "-whole-module-optimization",
        "-package-name",
        "ChecklistMac",
        "-emit-object",
    ]);
    for file in [
        "Bridge/Owner.swift",
        "Bridge/Pairing.swift",
        "Bridge/Recovery.swift",
        "Bridge/Entrypoints.swift",
        "Bridge/Window.swift",
        "Bridge/Menu.swift",
        "Bridge/Preferences.swift",
        "Bridge/Export.swift",
        "Bridge/Capture.swift",
        "Sources/ChecklistTransport/PrivateFileStore.swift",
        "Sources/ChecklistQuickCapture/QuickCaptureShortcut.swift",
    ] {
        println!("cargo:rerun-if-changed=../macos/{file}");
        swift.arg(format!("../macos/{file}"));
    }
    assert!(swift.arg("-o").arg(&out).status().unwrap().success());
    let sdk = Command::new("xcrun")
        .arg("--show-sdk-path")
        .output()
        .unwrap();
    assert!(sdk.status.success());
    println!(
        "cargo:rustc-link-search=native={}/usr/lib/swift",
        String::from_utf8(sdk.stdout).unwrap().trim()
    );
    println!("cargo:rustc-link-arg={}", out.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
}
