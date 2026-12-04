use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DispatchLoss {
    BeforeFirst,
    Receipt,
    BeforeRetry,
    InFlight,
    ShimEof,
    RemoteDenied,
    Live,
}

#[derive(Clone, Copy)]
enum Route {
    MacClaude,
    LinuxClaude,
    LinuxCodex,
    LinuxSupervisor,
}

#[tokio::test]
async fn mac_supervisor_refuses_a_write_when_verification_is_lost_after_dispatch_ack() {
    check_dispatch_loss(Route::MacClaude, DispatchLoss::BeforeFirst).await;
    check_dispatch_loss(Route::MacClaude, DispatchLoss::Receipt).await;
}

#[tokio::test]
async fn mac_supervisor_dispatch_checks_retry_and_preserves_uncertain_id() {
    use DispatchLoss::*;
    for loss in [BeforeRetry, InFlight, ShimEof, Live] {
        check_dispatch_loss(Route::MacClaude, loss).await;
    }
}

#[tokio::test]
async fn linux_claude_cli_rechecks_first_send_and_retry_after_dispatch_ack() {
    check_linux_dispatch(Route::LinuxClaude).await;
}

#[tokio::test]
async fn linux_codex_cli_rechecks_first_send_and_retry_after_dispatch_ack() {
    check_linux_dispatch(Route::LinuxCodex).await;
}

#[tokio::test]
async fn linux_supervisor_without_capture_rechecks_first_send_and_retry() {
    check_linux_dispatch(Route::LinuxSupervisor).await;
}

#[tokio::test]
async fn linux_supervisor_without_capture_closes_after_remote_write_refusal() {
    check_dispatch_loss(Route::LinuxSupervisor, DispatchLoss::RemoteDenied).await;
}

async fn check_linux_dispatch(route: Route) {
    for loss in [
        DispatchLoss::BeforeFirst,
        DispatchLoss::BeforeRetry,
        DispatchLoss::Live,
    ] {
        check_dispatch_loss(route, loss).await;
    }
}

async fn check_dispatch_loss(route: Route, loss: DispatchLoss) {
    use DispatchLoss::*;
    let held = Arc::new(HeldWrite::default());
    let mut fixture = DeadlineFixture::with_held_write(Duration::ZERO, Some(held.clone())).await;
    let command = fixture.command;
    let (broker, shim) = UnixStream::pair().unwrap();
    let source = Arc::new(VerifiedMacRoot::default());
    let mut binding = binding();
    let (provider, scope) = match route {
        Route::MacClaude => ("claude", "claude_desktop"),
        Route::LinuxClaude => ("claude", "claude_cli"),
        Route::LinuxCodex => ("codex", "codex_cli"),
        Route::LinuxSupervisor => ("codex", "codex_desktop"),
    };
    binding.provider = provider.into();
    binding.binding_scope = scope.into();
    let capture = match route {
        Route::MacClaude => Some(source.clone()),
        Route::LinuxClaude | Route::LinuxCodex => Some(Arc::new(VerifiedMacRoot::default())),
        Route::LinuxSupervisor => None,
    };
    let host = serve_bound_fixture_channel(
        &mut fixture.machine,
        broker,
        &binding,
        capture,
        async |_| {
            if !matches!(route, Route::MacClaude) && source.0.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("fixture pinned holder lost"));
            }
            Ok(None)
        },
    );
    let client = dispatch_loss_client(shim, &source, &held, loss, command);
    timeout(Duration::from_secs(8), async { tokio::join!(host, client) })
        .await
        .unwrap();
    let expected = usize::from(!matches!(loss, BeforeFirst | Receipt)) + usize::from(loss == Live);
    let attempts = fixture.attempts.load(Ordering::Relaxed);
    assert_eq!(attempts, expected, "{loss:?}");
}

async fn dispatch_loss_client(
    shim: UnixStream,
    source: &VerifiedMacRoot,
    held: &HeldWrite,
    loss: DispatchLoss,
    command: Uuid,
) {
    use DispatchLoss::*;
    let mut shim = BufReader::new(shim);
    assert_eq!(channel_frame(&mut shim).await, json!({"ready":true}));
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "broker_deadline_ms":deadline_ms(Duration::from_secs(5)),
        "params":{"name":"fixture_write","arguments":{}}});
    if loss == Receipt {
        request["params"]["arguments"]["command_id"] = json!(command);
    }
    let notice = channel_exchange(&mut shim, &request).await;
    assert_eq!(notice["dispatch_command_id"], json!(command));
    let early_loss = matches!(loss, BeforeFirst | Receipt);
    source.0.store(early_loss, Ordering::SeqCst);
    let ack = json!({"id":1,"acknowledged_command_id":command});
    write_frame(&mut shim, &ack).await.unwrap();
    if !early_loss {
        dispatch_after_ack(&mut shim, source, held, loss).await;
    }
    check_dispatch_reply(&mut shim, loss, command).await;
}

async fn dispatch_after_ack(
    shim: &mut BufReader<UnixStream>,
    source: &VerifiedMacRoot,
    held: &HeldWrite,
    loss: DispatchLoss,
) {
    use DispatchLoss::*;
    held.started.notified().await;
    source
        .0
        .store(matches!(loss, BeforeRetry | InFlight), Ordering::SeqCst);
    if loss == ShimEof {
        shim.shutdown().await.unwrap();
    }
    if loss == RemoteDenied {
        *held.response.lock().unwrap() = Some(StatusCode::FORBIDDEN);
    }
    if loss != InFlight {
        held.release.notify_one();
    }
}

async fn check_dispatch_reply(shim: &mut BufReader<UnixStream>, loss: DispatchLoss, command: Uuid) {
    use DispatchLoss::*;
    use checklist_client::commands::mcp::channel::read_frame;
    if loss == ShimEof {
        assert!(read_frame(shim, 4096).await.unwrap().is_none());
        return;
    }
    let response = channel_frame(shim).await;
    let data = &response["result"]["structuredContent"];
    match loss {
        BeforeFirst | RemoteDenied => assert_eq!(data["error"]["code"], "NOT_AUTHORIZED"),
        Live => assert_eq!(data["command_outcome"], "succeeded"),
        _ => assert_unknown(&response, command),
    }
    if loss != Live {
        assert!(read_frame(shim, 4096).await.unwrap().is_none());
    }
}
