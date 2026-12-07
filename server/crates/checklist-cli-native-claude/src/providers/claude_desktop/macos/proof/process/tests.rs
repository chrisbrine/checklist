use super::*;

#[test]
fn mac_supervisor_audit_pin_rejects_pid_reuse_and_same_image_reexec() {
    let initial = Process::fixture(42, 20, (12, 99));
    let shim = (42, (501, 20), initial.started);
    let token = [501, 501, 20, 501, 20, 42, 100, initial.version];
    assert!(matches_peer(&token, shim, initial));
    for changed in [
        Process {
            version: initial.version + 1,
            ..initial
        },
        Process {
            started: (13, 1),
            ..initial
        },
        Process { pid: 43, ..initial },
        Process {
            uid: 502,
            ..initial
        },
        Process { gid: 21, ..initial },
    ] {
        assert!(!matches_peer(&token, shim, changed));
    }
}

#[test]
fn mac_supervisor_kernel_process_generation_and_workspace_are_readable() {
    let pid = std::process::id();
    let process = Process::read(pid).unwrap();
    assert_eq!(process.pid, pid);
    assert_ne!(process.version, 0);
    let cwd = workspace(pid).unwrap();
    let here = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
    assert_eq!(cwd.path, here);
    assert_ne!(cwd.inode, 0);
}

#[test]
fn mac_supervisor_lineage_rejects_a_reused_parent_pid_or_reexec() {
    let child = Process::fixture(42, 20, (12, 99));
    let parent = Process::fixture(20, 1, (11, 88));
    assert!(child.is_child_of(parent));
    let reused = Process {
        unique_id: 80,
        ..parent
    };
    assert!(!child.is_child_of(reused));
    let reexec = Process {
        version: parent.version + 1,
        ..parent
    };
    assert!(!child.is_child_of(reexec));
}

#[test]
fn mac_supervisor_workspace_device_keeps_the_darwin_dev_t_representation() {
    assert_eq!(device_number(13), 13);
    assert_eq!(device_number(0x8000_0000), i32::MIN as u64);
}

#[tokio::test]
async fn mac_supervisor_connected_socket_has_the_kernel_peer_audit_token() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let current = Process::read(std::process::id()).unwrap();
    let token = audited_peer(
        &stream,
        current.pid.try_into().unwrap(),
        (current.uid, current.gid),
        current.started,
    )
    .unwrap();
    assert_eq!(token[7], current.version);
}
