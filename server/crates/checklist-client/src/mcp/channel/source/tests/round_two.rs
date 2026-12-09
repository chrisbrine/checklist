use super::*;
use crate::commands::mcp::channel::source_upload::{send_put, transfer_request};
use std::sync::mpsc;
use tokio::{sync::oneshot, time::timeout};

#[tokio::test]
async fn source_put_outlasts_the_regular_client_read_timeout() {
    let delayed = test_put(Duration::from_secs(56), Duration::from_secs(65));
    let cut_off = test_put(Duration::from_millis(400), Duration::from_millis(100));
    let (delayed, cut_off) = tokio::join!(delayed, cut_off);
    assert!(delayed.is_ok());
    assert!(matches!(
        cut_off,
        Err(CaptureFailure::Upstream(Error::Network))
    ));
}

async fn test_put(delay: Duration, budget: Duration) -> Result<(), CaptureFailure> {
    let fixture = CaptureFixture::new();
    let (release, hold) = oneshot::channel();
    let (session, requests) = scripted_server(vec![Reply::CapturePut(hold, budget > delay)]).await;
    let put = transfer_request(
        &session,
        &fixture.transfer(session.origin()),
        ARCHIVE.len() as u64,
        Digest::hash(ARCHIVE),
        Some(Instant::now() + budget),
    )?
    .header("content-length", ARCHIVE.len())
    .body(ARCHIVE);
    let mut verify = |_| std::future::ready(Ok(None));
    let mut check = super::super::super::LiveBinding::new(None, &mut verify);
    let respond = async {
        tokio::time::sleep(delay).await;
        release.send(()).unwrap();
    };
    let send = send_put(put, "SOURCE_UPLOAD_REFUSED", &mut check);
    let (result, ()) = tokio::join!(timeout(budget + Duration::from_millis(150), send), respond);
    fixture.assert_put(&requests.await.unwrap()[0]);
    result.expect("PUT outlived its response budget")
}

#[tokio::test]
async fn source_close_after_store_before_commit_recovers_on_a_new_channel() {
    let original = CaptureFixture::new();
    let mut fresh = CaptureFixture::new();
    fresh.upload = original.upload;
    fresh.object = original.object.clone();
    let (stored, storage) = oneshot::channel();
    let (session, requests) = scripted_server_with(|origin| {
        original
            .start(origin, Reply::HoldAfter(stored))
            .into_iter()
            .chain([capture_ticket(ATTEMPT)])
            .chain(fresh.recover_staged())
            .chain([fresh.published(), fresh.registered(), fresh.registered()])
            .collect()
    })
    .await;
    let mut mcp = Mcp::new(session.clone());
    let (accepted, _) = exchange(&mut mcp, None, Duration::from_millis(650)).await;
    assert_eq!(accepted_id(&accepted), original.registration);
    storage.await.unwrap();
    drop(mcp); // The entire channel's private state is gone.
    let (done, _) = exchange(&mut Mcp::new(session), None, Duration::from_secs(2)).await;
    fresh.assert_registered(&done);
    let requests = requests.await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path.starts_with("/archive"))
            .count(),
        1
    );
    original.assert_put(&requests[5]);
    fresh.assert_commit(&requests[12]);
    fresh.assert_registration(&requests[13]);
}

impl CaptureFixture {
    fn recover_staged(&self) -> [Reply; 5] {
        let mut data = self.object.clone();
        data["state"] = json!("reserved");
        data["staged_recovery"] = json!(true);
        data["upload_id"] = json!(self.upload);
        [
            capture_ticket(ATTEMPT),
            self.registration_admission(),
            admission(self.reservation, PROOF),
            Reply::Json(
                "200 OK",
                json!({
                    "command_id":self.reservation,"command_outcome":"succeeded","data":data
                }),
            ),
            admission(self.commit, PROOF),
        ]
    }
}

struct GatedStage {
    gate: std::sync::Mutex<Option<(oneshot::Sender<()>, mpsc::Receiver<()>)>>,
}

impl SourceCapture for GatedStage {
    fn stage(&self, _: &[String], _: Instant) -> io::Result<(StagedFile, Value)> {
        let (started, finish) = self.gate.lock().unwrap().take().unwrap();
        started.send(()).unwrap();
        finish.recv_timeout(Duration::from_secs(5)).unwrap();
        Err(io::Error::other("SOURCE_CAPTURE_FAILED"))
    }
}

#[tokio::test]
async fn source_closing_channel_releases_its_runtime_while_staging_is_still_running() {
    let fixture = CaptureFixture::new();
    let (session, requests) = scripted_server(vec![
        capture_ticket(ATTEMPT),
        fixture.registration_admission(),
        capture_ticket(ATTEMPT),
    ])
    .await;
    let (running, stage_started) = oneshot::channel();
    let (release, finish) = mpsc::channel();
    let (ended, channel_ended) = oneshot::channel();
    let host = GatedStage {
        gate: std::sync::Mutex::new(Some((running, finish))),
    };
    let connection = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(start_gated_capture(session, host, fixture.registration));
        drop(runtime);
        ended.send(()).unwrap();
    });
    timeout(Duration::from_secs(2), stage_started)
        .await
        .unwrap()
        .unwrap();
    let result = timeout(Duration::from_secs(2), channel_ended).await;
    release.send(()).unwrap();
    connection.join().unwrap();
    result.unwrap().unwrap();
    assert_eq!(requests.await.unwrap().len(), 3);
}

async fn start_gated_capture(session: Session, host: GatedStage, registration: Uuid) {
    let mut mcp = Mcp::new(session);
    let (accepted, _) = exchange_request(
        &mut mcp,
        capture_request(None),
        None,
        Duration::from_millis(650),
        host,
    )
    .await;
    assert_eq!(accepted_id(&accepted), registration);
}
