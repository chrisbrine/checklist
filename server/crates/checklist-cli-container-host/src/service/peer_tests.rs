use super::*;
use crate::{admission::ProviderKind, procfs::Process};
use std::{os::unix::net::UnixStream, process::Command};

fn holder(peer: &UnixStream) -> std::process::Child {
    let stdin = peer.try_clone().unwrap();
    Command::new("sleep")
        .arg("30")
        .stdin(OwnedFd::from(stdin))
        .spawn()
        .unwrap()
}

/// A config whose current shim is the root-owned `/usr/bin/env` and whose previous
/// shim is `previous`.
fn shims(previous: &Path, sha256: &str) -> io::Result<Vec<(u64, u64)>> {
    let current = std::fs::read("/usr/bin/env").unwrap();
    let hex = |bytes: &[u8]| {
        let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
        digest
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let config: Config = serde_json::from_value(serde_json::json!({
        "socket": "/run/test.sock", "shim_path": "/usr/bin/env", "shim_sha256": hex(&current),
        "previous_shim": {"path": previous, "sha256": sha256},
        "uid": 1000, "gid": 1000, "providers": [], "issuers": []
    }))
    .unwrap();
    pinned_shims(&config)
}

#[test]
fn the_previous_shim_is_pinned_with_the_same_checks() {
    let missing = Path::new("/nonexistent/checklist.previous");
    assert_eq!(shims(missing, &"a".repeat(64)).unwrap().len(), 1);
    let true_bytes = std::fs::read("/usr/bin/true").unwrap();
    let digest = ring::digest::digest(&ring::digest::SHA256, &true_bytes);
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let both = shims(Path::new("/usr/bin/true"), &hex).unwrap();
    assert_eq!(both.len(), 2);
    assert_ne!(both[0], both[1]);
    assert!(shims(Path::new("/usr/bin/true"), &"a".repeat(64)).is_err());
    let own = std::env::temp_dir().join(format!("cl-previous-{}", std::process::id()));
    std::fs::write(&own, &true_bytes).unwrap();
    let refused = shims(&own, &hex);
    std::fs::remove_file(&own).unwrap();
    assert!(
        refused.is_err(),
        "a file that the test user owns was pinned"
    );
}

/// The test process is the shim and the host; a child process is the provider.
#[test]
fn a_socket_end_admits_only_a_peer_held_by_the_provider_alone() {
    let proc = Path::new("/proc");
    let (local, peer) = UnixStream::pair().unwrap();
    let (mut provider, mut extra) = (holder(&peer), holder(&peer));
    let fd = OwnedFd::from(local);
    // The shim keeps its socket open while the host checks it.
    let shim = Stdio {
        fd,
        kind: Kind::Socket,
    };
    let net = std::fs::File::open("/proc/self/ns/net").unwrap();
    let net = net.as_fd();
    let end = End::of(&shim, net).unwrap();
    let container = LiveContainer {
        name: "test".into(),
        id: String::new(),
        pid_namespace: String::new(),
        mount_namespace: String::new(),
        net_namespace: String::new(),
    };
    let pid = |child: &std::process::Child| child.id().cast_signed();
    let me = std::process::id().cast_signed();
    let stat = |pid| (pid, Process::new(proc, pid).stat().unwrap());
    let admission = Admission {
        container: &container,
        provider: ProviderKind::Claude,
        shim: stat(me),
        parent: stat(pid(&provider)),
    };
    drop(peer);
    // The scope stands in for the container's cgroup tree plus the host.
    let ends = [end];
    let scoped = |pids: &[i32]| verify_ends(&ends, &admission, (proc, pids), me, net);
    // A thread of another test that ends during a look at this process gives `EACCES`. Look again.
    let settled = |pids: &[i32]| {
        let unclear = Err(Refusal::Unavailable);
        let mut looks = (0..100).map(|_| scoped(pids));
        looks.find(|seen| *seen != unclear).unwrap_or(unclear)
    };
    let outside = settled(&[me, pid(&provider)]);
    let refused = settled(&[me, pid(&provider), pid(&extra)]);
    extra.kill().unwrap();
    extra.wait().unwrap();
    let admitted = settled(&[me, pid(&provider), pid(&extra)]);
    provider.kill().unwrap();
    provider.wait().unwrap();
    assert_eq!(outside, Ok(()), "a holder outside the scope is not read");
    assert_eq!(refused, Err(Refusal::ExtraHolder));
    assert_eq!(admitted, Ok(()));
    assert!(scoped(&[me, pid(&provider)]).is_err());
}
