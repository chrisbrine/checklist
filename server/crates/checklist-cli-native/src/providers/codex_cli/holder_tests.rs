use super::*;
use std::{fs, os::unix::fs::symlink};
use tokio::sync::oneshot;

fn descriptor_inventory() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("cl-holder-{}", uuid::Uuid::new_v4()));
    let shim = root.join("20/task/21/fd");
    let sibling = root.join("30/task/31/fd");
    let empty = root.join("30/task/30/fd");
    for path in [&shim, &sibling, &empty] {
        fs::create_dir_all(path).unwrap();
    }
    symlink("socket:[45]", shim.join("8")).unwrap();
    symlink("socket:[54]", sibling.join("2")).unwrap();
    root
}

#[test]
fn linux_broker_inventory_requires_the_exact_sole_process_holder() {
    let root = descriptor_inventory();
    let sole = verify_inventory(&root, 20, 45);
    let missing = verify_inventory(&root, 20, 111);
    let wrong = verify_inventory(&root, 30, 45);

    symlink("socket:[45]", root.join("30/task/31/fd/3")).unwrap();
    let shared = verify_inventory(&root, 20, 45);
    fs::remove_dir_all(root).unwrap();
    assert!(sole.is_ok());
    assert!(missing.is_err());
    assert!(wrong.is_err());
    assert!(shared.is_err());
}

#[tokio::test]
async fn linux_broker_refuses_a_second_holder_appearing_during_the_reply() {
    let root = descriptor_inventory();
    let (started, waiting) = oneshot::channel();
    let (respond, reply) = oneshot::channel();
    let exchange = verify_around_exchange(
        || verify_inventory(&root, 20, 45),
        await_reply(started, reply),
    );
    let supervisor = add_holder_before_reply(&root, waiting, respond);
    let (result, ()) = tokio::join!(exchange, supervisor);
    fs::remove_dir_all(root).unwrap();
    assert!(result.is_err());
}

#[test]
fn linux_broker_staging_rechecks_the_holder_after_request_admission() {
    let root = descriptor_inventory();
    let verify = || verify_inventory(&root, 20, 45);
    let admitted = verify();
    symlink("socket:[45]", root.join("30/task/31/fd/3")).unwrap();
    let staged = stage_verified_file(verify, unexpected_stage);
    fs::remove_dir_all(root).unwrap();
    assert!(admitted.is_ok());
    assert!(staged.is_err());
}

#[tokio::test]
async fn linux_broker_revoked_launch_blocks_request_and_file_stage() {
    let changed = || Err(io::Error::other("fixture launch changed"));
    let request = verify_around_exchange(changed, unexpected_dispatch()).await;
    let staged = stage_verified_file(changed, unexpected_stage);
    assert!(request.is_err());
    assert!(staged.is_err());
}

fn unexpected_stage() -> io::Result<()> {
    panic!("a file was staged after the authority check should have refused")
}

async fn unexpected_dispatch() -> io::Result<()> {
    panic!("a request ran after the authority check should have refused")
}

async fn await_reply(
    started: oneshot::Sender<()>,
    reply: oneshot::Receiver<&str>,
) -> io::Result<()> {
    started.send(()).unwrap();
    assert_eq!(reply.await.map_err(io::Error::other)?, "verified binding");
    Ok(())
}

async fn add_holder_before_reply(
    root: &Path,
    waiting: oneshot::Receiver<()>,
    respond: oneshot::Sender<&str>,
) {
    waiting.await.unwrap();
    symlink("socket:[45]", root.join("30/task/31/fd/3")).unwrap();
    respond.send("verified binding").unwrap();
}
