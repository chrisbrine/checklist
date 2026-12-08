use super::*;
use crate::desktop_providers::claude::{Endpoint, peer::Peer};
use checklist_cli_native_proof::macos::processes::process_start;
use checklist_client::commands::Digest;

#[tokio::test]
async fn mac_supervisor_pending_greeting_loss_closes_without_a_broker_request() {
    use tokio::io::AsyncReadExt;

    let (route, _relay) = fixture(true);
    let (mut control, mut broker) = UnixStream::pair().unwrap();
    let (channel, _shim) = UnixStream::pair().unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        route.exchange(&mut control, &channel, Instant::now() + BUDGET, || {
            Err(io::Error::other("fixture binding lost during greeting"))
        }),
    )
    .await
    .expect("binding loss must close an idle pending greeting");
    assert_eq!(
        result.unwrap_err().to_string(),
        "fixture binding lost during greeting"
    );
    drop(control);
    let count = tokio::time::timeout(Duration::from_secs(1), broker.read(&mut [0]))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn mac_supervisor_pending_issuance_rechecks_binding_on_confirmation() {
    let (route, _relay) = fixture(true);
    let (mut control, mut broker) = UnixStream::pair().unwrap();
    let (channel, _shim) = UnixStream::pair().unwrap();
    write_frame(&mut broker, &json!({"kind":"confirm"}))
        .await
        .unwrap();
    let result = route
        .exchange(&mut control, &channel, Instant::now() + BUDGET, || {
            Err(io::Error::other("fixture binding lost before issuance"))
        })
        .await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "fixture binding lost before issuance"
    );
    assert_eq!(
        broker.try_read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn mac_supervisor_pending_issuance_confirmed_before_delivery() {
    let (route, _relay) = fixture(true);
    let (mut control, mut broker) = UnixStream::pair().unwrap();
    let (channel, _shim) = UnixStream::pair().unwrap();
    let supervisor = route.exchange(&mut control, &channel, Instant::now() + BUDGET, || Ok(()));
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            supervisor,
            async move { confirm_fixture(&mut broker).await }
        )
    })
    .await
    .unwrap();
    assert_eq!(
        result.unwrap_err().to_string(),
        "Mac conversation proof control refused at challenge delivery: \
         the broker closed the control channel"
    );
}

#[tokio::test]
async fn mac_supervisor_pending_wrong_or_missing_relay_cannot_confirm_issuance() {
    for missing in [false, true] {
        let (route, relay) = fixture(missing);
        let _live_relay = (!missing).then_some(relay);
        let (mut control, mut broker) = UnixStream::pair().unwrap();
        let (channel, _shim) = UnixStream::pair().unwrap();
        write_frame(&mut broker, &json!({"kind":"confirm"}))
            .await
            .unwrap();
        assert!(
            route
                .exchange(&mut control, &channel, Instant::now() + BUDGET, || Ok(()))
                .await
                .is_err()
        );
        assert_eq!(
            broker.try_read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

#[tokio::test]
async fn mac_supervisor_pending_control_rejects_early_admission_and_wrong_attempt() {
    reject_request(json!({"kind":"admit"})).await;
    reject_request(json!({
        "kind":"deliver","sealed_challenge":"A".repeat(80),"attempt":Uuid::new_v4()
    }))
    .await;
}

async fn reject_request(request: serde_json::Value) {
    let (route, _relay) = fixture(true);
    let (mut control, mut broker) = UnixStream::pair().unwrap();
    let (channel, shim) = UnixStream::pair().unwrap();
    let supervisor = route.exchange(&mut control, &channel, Instant::now() + BUDGET, || Ok(()));
    let step = if request["kind"] == "deliver" {
        "challenge delivery"
    } else {
        "greeting check"
    };
    let request = async {
        if request["kind"] == "deliver" {
            confirm_fixture(&mut broker).await;
        }
        write_frame(&mut broker, &request).await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(supervisor, request)
    })
    .await
    .unwrap();
    assert_eq!(
        result.unwrap_err().to_string(),
        format!("Mac conversation proof control refused at {step}: unexpected control frame")
    );
    assert_eq!(
        shim.try_read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

async fn confirm_fixture(broker: &mut UnixStream) {
    write_frame(broker, &json!({"kind":"confirm"}))
        .await
        .unwrap();
    let reply = read_frame(&mut BufReader::new(broker), 256)
        .await
        .unwrap()
        .unwrap();
    let reply: serde_json::Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply, json!({"proof_current":true}));
}

fn fixture(correct_peer: bool) -> (Delivery, RelayFixture) {
    let conversation = Uuid::new_v4();
    let pid = std::process::id();
    let (uid, started_at) = process_start(pid).unwrap();
    let directory = Path::new("/tmp").join(format!("checklist-proof-{conversation}"));
    fs::create_dir(&directory).unwrap();
    let path = directory.join(format!("{pid}.sock"));
    let socket = RelayFixture {
        _listener: UnixListener::bind(&path).unwrap(),
        path,
    };
    let stamp = fs::symlink_metadata(&socket.path).unwrap();
    let relay = ProofRelay::bind(
        Endpoint {
            conversation,
            peer: Peer {
                pid,
                uid,
                started_at: started_at + u64::from(!correct_peer),
            },
            path: socket.path.clone(),
            device: std::os::unix::fs::MetadataExt::dev(&stamp),
            inode: std::os::unix::fs::MetadataExt::ino(&stamp),
        },
        "uds:/fixture/owner.sock".into(),
    )
    .unwrap();
    let delivery = Delivery {
        target: ConversationProofTarget {
            worker_generation: uuid::Builder::from_custom_bytes([1; 16]).into_uuid(),
            channel_pin: Digest::hash(b"fixture"),
            native_target: relay.target(),
            delivery_attempt: Uuid::new_v4(),
            reported_uuid: Some(conversation),
            signed_location: None,
        },
        relay,
    };
    (delivery, socket)
}

struct RelayFixture {
    _listener: UnixListener,
    path: PathBuf,
}

impl Drop for RelayFixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(self.path.parent().unwrap());
    }
}
