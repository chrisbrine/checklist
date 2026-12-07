use super::*;
use checklist_client::commands::{Digest, mcp::channel::read_value};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::time::timeout;

fn binding() -> BrokerBinding {
    BrokerBinding {
        provider: "codex".into(),
        native_installation: "fixture-installation".into(),
        conversation: "fixture-conversation".into(),
        subagent: None,
        parent_session: None,
        workspace_id: "fixture-workspace".into(),
        root_ref: "fixture-root".into(),
        root_fingerprint: Digest::hash(b"fixture"),
        binding_scope: "codex_desktop".into(),
        roles: ["worker".into()].into(),
        capabilities: Default::default(),
    }
}

#[tokio::test]
async fn mac_supervisor_verifies_on_control_request_and_checks_again_after_credential_lookup() {
    let (server, peer) = UnixStream::pair().unwrap();
    let checked = AtomicUsize::new(0);
    let rotated = AtomicUsize::new(0);
    let binding = binding();
    let current = json!({"fixture":"current-machine"});
    let broker = control(
        server,
        &binding,
        || async {
            rotated.fetch_add(1, Ordering::Relaxed);
            Ok(current.clone())
        },
        || {
            checked.fetch_add(1, Ordering::Relaxed);
            Ok(())
        },
    );
    let client = check_rotation(peer, &binding, &current);
    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(broker, client)
    })
    .await
    .unwrap();
    result.unwrap();
    assert_eq!(checked.load(Ordering::Relaxed), 3);
    assert_eq!(rotated.load(Ordering::Relaxed), 1);
}

async fn check_rotation(peer: UnixStream, binding: &BrokerBinding, current: &Value) {
    let mut peer = BufReader::new(peer);
    for reenroll in [false, true] {
        write_frame(
            peer.get_mut(),
            &json!({"verify_binding":true,"reenroll":reenroll}),
        )
        .await
        .unwrap();
        let reply = read_value(&mut peer).await.unwrap();
        assert_eq!(reply["verified_binding"], json!(binding));
        assert_eq!(
            reply.get("machine_credentials"),
            reenroll.then_some(current)
        );
    }
}

#[tokio::test]
async fn mac_supervisor_revocation_closes_without_issuing_a_verified_binding() {
    let (server, peer) = UnixStream::pair().unwrap();
    let binding = binding();
    let broker = control(
        server,
        &binding,
        || async { unreachable!() },
        || Err(io::Error::other("fixture launch revoked")),
    );
    let client = async {
        let mut peer = BufReader::new(peer);
        write_frame(
            peer.get_mut(),
            &json!({"verify_binding":true,"reenroll":false}),
        )
        .await
        .unwrap();
        assert!(read_frame(&mut peer, 256).await.unwrap().is_none());
    };
    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(broker, client)
    })
    .await
    .unwrap();
    assert!(result.is_err());
}

#[tokio::test]
async fn mac_supervisor_eof_supplies_no_native_closure_evidence() {
    let (server, peer) = UnixStream::pair().unwrap();
    drop(peer);
    let result = timeout(
        Duration::from_secs(1),
        control(
            server,
            &binding(),
            || async { unreachable!() },
            || unreachable!(),
        ),
    )
    .await
    .unwrap();
    assert!(result.is_ok());
}
