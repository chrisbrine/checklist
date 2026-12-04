use super::*;
use std::process::Command;

#[tokio::test]
async fn linux_broker_protects_shim_before_connecting_its_socket() {
    if ran_isolated("linux_broker_protects_shim_before_connecting_its_socket") {
        return;
    }
    let missing = std::env::temp_dir().join(format!("cl-unused-{}", Uuid::new_v4()));
    assert!(open_shim(&missing, "https://fixture.test").await.is_err());
    let zero: libc::c_ulong = 0;
    // SAFETY: this queries dumpability in the isolated test process.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_GET_DUMPABLE, zero, zero, zero, zero) },
        0
    );
}

#[tokio::test]
async fn refuses_to_read_credentials_while_dumpable() {
    if ran_isolated("refuses_to_read_credentials_while_dumpable") {
        return;
    }
    let (one, zero): (libc::c_ulong, libc::c_ulong) = (1, 0);
    // SAFETY: the isolated test process changes only its own dumpability.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, one, zero, zero, zero) },
        0
    );
    let mut input = &b"synthetic bootstrap frame\n"[..];
    let error = read_protected_frame(&mut input).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(input, b"synthetic bootstrap frame\n");
    protect_credentials().unwrap();
    assert_eq!(
        read_protected_frame(&mut input).await.unwrap(),
        b"synthetic bootstrap frame"
    );
}

fn ran_isolated(test: &str) -> bool {
    const CHILD: &str = "CHECKLIST_6A_TEST_DUMPABLE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return false;
    }
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("providers::host::tests::{test}")])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
    true
}
