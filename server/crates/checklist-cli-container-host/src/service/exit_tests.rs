//! CL-830: what the log says about a connection that never became a served channel. The ends of a
//! served channel are in `serving/tests/ended_tests.rs`.

use super::*;
use crate::journal::taken;
use tokio::io::AsyncReadExt;

/// A host whose container user is this process's user, or another one.
fn host(same_user: bool, places: usize) -> Arc<Host> {
    // SAFETY: both calls only read this process's IDs.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let config = serde_json::json!({
        "socket":"/tmp/unused.sock","shim_path":"/tmp/unused","shim_sha256":"a",
        "uid":uid + u32::from(!same_user),"gid":gid,"providers":[],"issuers":[]});
    Arc::new(Host {
        config: serde_json::from_value(config).unwrap(),
        proc: PathBuf::from("/proc"),
        shims: Vec::new(),
        containers: ContainerCache::default(),
        live: Gate::new(places, places),
        live_ro: Gate::new(places, places),
    })
}

/// The reply line that the shim reads to its end.
async fn reply(mut shim: UnixStream) -> String {
    let mut line = String::new();
    shim.read_to_string(&mut line).await.unwrap();
    line
}

#[tokio::test]
async fn a_connection_without_a_place_in_admission_is_refused_with_a_reason_in_the_log() {
    let (shim, peer) = UnixStream::pair().unwrap();
    let serve = Arc::new(|_: Arc<Channel>| async { Ok(()) });
    start(&host(true, 1), &serve, &Gate::new(0, 0), peer, true);
    assert!(reply(shim).await.contains("HOST_BUSY"));
    let log = taken();
    assert!(
        log[0].starts_with("no free place in admission (peer container "),
        "{log:?}"
    );
    assert!(log[0].ends_with(", read-only true)"), "{log:?}");
    assert_eq!(log[1..], ["refused HOST_BUSY"]);
}

#[test]
fn a_channel_without_a_free_place_is_refused_with_a_reason_in_the_log() {
    let refused = host(true, 0).slot("synthetic", false).err();
    assert_eq!(refused, Some(Refusal::Busy));
    assert_eq!(
        taken(),
        ["no free channel place (container=synthetic ro=false)"]
    );
}

#[tokio::test]
async fn a_connection_that_admission_refuses_logs_its_code() {
    let (shim, peer) = UnixStream::pair().unwrap();
    let permit = Gate::new(1, 1).try_acquire("synthetic").unwrap();
    let serve = Arc::new(|_: Arc<Channel>| async { Ok(()) });
    host(false, 1).connection(peer, permit, false, serve).await;
    assert!(reply(shim).await.contains("WRONG_USER"));
    assert_eq!(taken(), ["refused WRONG_USER"]);
}
