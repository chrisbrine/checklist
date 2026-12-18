use super::*;
use checklist_client::commands::Digest;

pub(in crate::machine_host::broker) fn fixture_binding() -> BrokerBinding {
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
async fn mac_supervisor_private_control_rejects_nonroot_before_signature() {
    use tokio::io::BufReader;

    let (control, _peer) = UnixStream::pair().unwrap();
    let (input, output) = control.into_split();
    let control = Control {
        input: BufReader::new(input),
        output,
        owner: 501,
    };
    assert!(supervisor(&control).is_err());
}
#[tokio::test]
async fn mac_supervisor_worker_observes_control_eof_while_shim_is_idle() {
    use tokio::{io::BufReader, time::timeout};

    let (control, remote) = UnixStream::pair().unwrap();
    let (input, output) = control.into_split();
    let mut control = Control {
        input: BufReader::new(input),
        output,
        owner: 501,
    };
    let binding = fixture_binding();
    let (_still_idle, requests) = mpsc::channel(1);
    drop(remote);
    timeout(
        std::time::Duration::from_secs(1),
        verify_control(&mut control, &binding, None, requests),
    )
    .await
    .unwrap()
    .unwrap();
}
