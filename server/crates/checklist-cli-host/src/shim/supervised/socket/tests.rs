use super::*;

#[tokio::test]
async fn mac_supervisor_kernel_requires_reciprocal_socket_holder() {
    let pid = std::process::id() as i32;
    let (a, b) = UnixStream::pair().unwrap();
    assert!(check_holder(&a, pid).is_ok());
    assert!(check_holder(&a, 0).is_err());
    drop(b);
    assert!(check_holder(&a, pid).is_err());
}

#[tokio::test]
async fn mac_supervisor_exclusive_holder_requires_root() {
    let (a, _b) = UnixStream::pair().unwrap();
    // SAFETY: geteuid reads the current process credentials.
    if unsafe { libc::geteuid() } != 0 {
        let error = check_exclusive_holder(&a, std::process::id() as i32).unwrap_err();
        assert!(error.to_string().contains("requires root"));
    }
}
