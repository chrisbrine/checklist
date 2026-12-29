use super::{dacl, dpapi, fs as win_fs};
use std::{
    fs,
    io::{Read, Seek, Write},
    path::PathBuf,
    process::Command,
};
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cl-win32-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn private_dir_and_file_enforce_user_only_dacl_and_reject_weakened_acls() {
    let temp = TempDir::new("dacl");
    let priv_dir = temp.0.join("private");
    let dir_handle = dacl::create_private_dir(&priv_dir).unwrap();
    assert!(dacl::verify_user_only_dacl(&dir_handle).is_ok());

    dacl::write_private_file(&priv_dir, "secret.json", br#"{"ok":true}"#).unwrap();
    let target = priv_dir.join("secret.json");
    assert_eq!(dacl::read_private_file(&target, 1024).unwrap(), br#"{"ok":true}"#);

    // Granting Users read access must cause read_private_file to fail closed.
    let status = Command::new("icacls")
        .arg(&target)
        .args(["/grant", "*S-1-5-32-545:(R)"])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(dacl::read_private_file(&target, 1024).is_err());

    // Atomic rewrite restores the strict user-only DACL.
    dacl::write_private_file(&priv_dir, "secret.json", br#"{"rotated":true}"#).unwrap();
    assert_eq!(
        dacl::read_private_file(&target, 1024).unwrap(),
        br#"{"rotated":true}"#
    );
}

#[test]
fn workspace_containment_rejects_ntfs_junction_hardlink_ads_and_reserved_names() {
    let temp = TempDir::new("contain");
    let outside = temp.0.join("outside");
    let root_path = temp.0.join("workspace");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(root_path.join("sub")).unwrap();
    fs::write(outside.join("secret.txt"), b"outside").unwrap();
    fs::write(root_path.join("sub/ok.txt"), b"inside").unwrap();
    fs::hard_link(outside.join("secret.txt"), root_path.join("hard.txt")).unwrap();

    // Create a real NTFS directory junction (works without admin privileges).
    let junction = root_path.join("junc");
    let mk = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .status()
        .unwrap();
    assert!(mk.success());

    let root = win_fs::open_canonical_root(&root_path).unwrap();
    let (file, info) = win_fs::open_beneath_no_reparse(&root, "sub/ok.txt", true, false).unwrap();
    assert!(info.is_regular_file() && info.links == 1 && info.size == 6);
    drop(file);

    for bad in [
        "junc",
        "junc/secret.txt",
        "../outside/secret.txt",
        "sub/ok.txt:ads",
        "CON",
        "sub/NUL.txt",
        "sub\\ok.txt",
    ] {
        assert!(
            win_fs::open_beneath_no_reparse(&root, bad, true, false).is_err(),
            "expected refusal for {bad}"
        );
    }
    let (_, hard_info) = win_fs::open_beneath_no_reparse(&root, "hard.txt", true, false).unwrap();
    assert!(hard_info.links > 1);
    let _ = fs::remove_dir(&junction);
}

#[test]
fn delete_on_close_temp_file_is_private_and_vanishes_on_drop() {
    let mut file = win_fs::create_delete_on_close_temp("cl-stage").unwrap();
    let path = win_fs::final_path(&file).unwrap();
    file.write_all(b"ephemeral payload").unwrap();
    file.rewind().unwrap();
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).unwrap();
    assert_eq!(buf, b"ephemeral payload");
    drop(file);
    assert!(!path.exists());
}

#[test]
fn dpapi_round_trips_credentials_and_rejects_tampering_or_wrong_entropy() {
    let secret = b"agent.access.secret-key-material";
    let entropy = b"checklist-machine-v1";
    let sealed = dpapi::protect_bytes(secret, Some(entropy)).unwrap();
    assert_ne!(sealed, secret);
    let opened = dpapi::unprotect_bytes(&sealed, Some(entropy)).unwrap();
    assert_eq!(opened, secret);
    assert!(dpapi::unprotect_bytes(&sealed, Some(b"wrong-entropy")).is_err());
    let mut tampered = sealed;
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    assert!(dpapi::unprotect_bytes(&tampered, Some(entropy)).is_err());
}
