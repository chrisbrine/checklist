#![cfg(unix)]

use std::process::Command;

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
