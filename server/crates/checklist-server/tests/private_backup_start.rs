#![cfg(unix)]

use std::{
    fs::{DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    process::Command,
};
use uuid::Uuid;

const SPEC: &str = "b93c9bfa-b762-4141-a9a9-488bc8f49d27";

fn bech32_step(chk: u32, value: u8) -> u32 {
    const GEN: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
    let top = chk >> 25;
    let mut next = ((chk & 0x01ff_ffff) << 5) ^ u32::from(value);
    for (i, g) in GEN.iter().enumerate() {
        if (top >> i) & 1 != 0 {
            next ^= *g;
        }
    }
    next
}

fn synthetic_age_identity() -> String {
    const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let hrp = "age-secret-key-";
    let mut data = Vec::with_capacity(58);
    let (mut acc, mut bits) = (0u32, 0u32);
    for byte in 0u8..32 {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            data.push(((acc >> bits) & 31) as u8);
        }
    }
    if bits > 0 {
        data.push(((acc << (5 - bits)) & 31) as u8);
    }
    let chk = hrp
        .bytes()
        .map(|b| b >> 5)
        .chain(std::iter::once(0))
        .chain(hrp.bytes().map(|b| b & 31))
        .chain(data.iter().copied())
        .chain([0u8; 6])
        .fold(1u32, bech32_step)
        ^ 1;
    for i in (0..6).rev() {
        data.push(((chk >> (5 * i)) & 31) as u8);
    }
    let encoded: String = data
        .into_iter()
        .map(|d| CHARSET[d as usize] as char)
        .collect();
    format!("{hrp}1{encoded}\n").to_ascii_uppercase()
}

fn write_test_age_key(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("age-key");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap()
        .write_all(synthetic_age_identity().as_bytes())
        .unwrap();
    path
}

#[test]
fn descriptor_worker_refuses_a_missing_fd_before_loading_configuration() {
    let result = Command::new("/bin/sh")
        .args(["-c", "exec 3<&-; exec \"$@\"", "private-worker-case"])
        .arg(env!("CARGO_BIN_EXE_checklist-server"))
        .arg("--private-backup-worker-btrfs-fd")
        .env_clear()
        .env(
            "CHECKLIST_SERVER_BACKUP_ROOT",
            "/path-fallback-is-forbidden",
        )
        .output()
        .expect("launch descriptor worker with fd 3 closed");
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("private backup root descriptor unavailable"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn private_worker_requires_its_identity_before_connecting_to_dependencies() {
    let result = Command::new(env!("CARGO_BIN_EXE_checklist-server"))
        .arg("--private-backup-worker")
        .env_clear()
        .env("CHECKLIST_SERVER_PROFILE", "local_http")
        .output()
        .expect("launch private worker without an identity setting");
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("private backup age identity is required"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn descriptor_delta_refuses_missing_fd_and_bad_arguments() {
    let missing_fd = Command::new("/bin/sh")
        .args(["-c", "exec 3<&-; exec \"$@\"", "delta-btrfs-fd-case"])
        .arg(env!("CARGO_BIN_EXE_checklist-server"))
        .args(["--seal-object-delta-btrfs-fd", SPEC])
        .env_clear()
        .env(
            "CHECKLIST_SERVER_BACKUP_ROOT",
            "/path-fallback-is-forbidden",
        )
        .output()
        .expect("launch descriptor delta with fd 3 closed");
    assert!(!missing_fd.status.success());
    assert!(
        String::from_utf8_lossy(&missing_fd.stderr)
            .contains("private backup root descriptor unavailable"),
        "{}",
        String::from_utf8_lossy(&missing_fd.stderr)
    );
    for args in [
        vec!["--seal-object-delta-btrfs-fd"],
        vec!["--seal-object-delta-btrfs-fd", SPEC, "extra"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_checklist-server"))
            .args(&args)
            .env_clear()
            .output()
            .expect("launch descriptor delta with invalid args");
        assert!(!output.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("expected no arguments"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn descriptor_delta_refuses_non_directory_fd_without_path_fallback() {
    let scratch = std::env::temp_dir().join(format!("checklist-delta-fd-{}", Uuid::new_v4()));
    DirBuilder::new().mode(0o700).create(&scratch).unwrap();
    let backup_dir = scratch.join("backup-root");
    DirBuilder::new().mode(0o700).create(&backup_dir).unwrap();
    let age_key = write_test_age_key(&scratch);

    let bad_fd = Command::new("/bin/sh")
        .args(["-c", "exec 3</dev/null; exec \"$@\"", "delta-bad-fd-case"])
        .arg(env!("CARGO_BIN_EXE_checklist-server"))
        .args(["--seal-object-delta-btrfs-fd", SPEC])
        .env_clear()
        .env("CHECKLIST_SERVER_PROFILE", "local_http")
        .env("CHECKLIST_SERVER_BACKUP_ROOT", &backup_dir)
        .env("CHECKLIST_SERVER_BACKUP_AGE_IDENTITY_FILE", &age_key)
        .output()
        .expect("launch descriptor delta with non-directory fd 3");
    assert!(!bad_fd.status.success());
    assert!(
        String::from_utf8_lossy(&bad_fd.stderr).contains("private backup root unavailable"),
        "{}",
        String::from_utf8_lossy(&bad_fd.stderr)
    );

    let unpinned = Command::new(env!("CARGO_BIN_EXE_checklist-server"))
        .args(["--seal-object-delta", SPEC])
        .env_clear()
        .env("CHECKLIST_SERVER_PROFILE", "local_http")
        .env("CHECKLIST_SERVER_BACKUP_ROOT", &backup_dir)
        .env("CHECKLIST_SERVER_BACKUP_AGE_IDENTITY_FILE", &age_key)
        .output()
        .expect("launch delta without pinned installation identity");
    assert!(!unpinned.status.success());
    assert!(
        String::from_utf8_lossy(&unpinned.stderr)
            .contains("private worker requires pinned server identity"),
        "{}",
        String::from_utf8_lossy(&unpinned.stderr)
    );
}
