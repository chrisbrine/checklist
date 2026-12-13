use super::*;

const START: &str = "/v1/auth/token/challenge";
const FINISH: &str = "/v1/auth/token/refresh";

#[tokio::test]
async fn machine_refresh_transport_failure_leaves_saved_chain_intact() {
    let tls = Tls::spawn(|_| Router::new()).await;
    let mut machine = identity_send::resume(&tls, installation());
    let old = machine.machine_enrollment().unwrap();
    drop(tls);
    let result = machine
        .refresh_fenced(|| panic!("challenge cannot rotate"))
        .await;
    assert!(matches!(result, Err(Error::Network)));
    assert_eq!(machine.machine_enrollment().unwrap(), old);
}

#[tokio::test]
async fn machine_refresh_never_dispatches_without_a_durable_fence() {
    let installation = installation();
    let hits = Arc::new(AtomicUsize::new(0));
    let tls = Tls::spawn(|origin| {
        let envelope = challenge(installation, origin, "token_refresh", FINISH);
        let calls = hits.clone();
        Router::new()
            .route(START, post(async move || Json(json!({"data":envelope}))))
            .route(
                FINISH,
                post(async move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    StatusCode::BAD_GATEWAY
                }),
            )
    })
    .await;
    let mut machine = identity_send::resume(&tls, installation);
    let old = machine.machine_enrollment().unwrap();
    let result = machine
        .refresh_fenced(|| Err(Error::Invalid("disk failed")))
        .await;
    assert!(matches!(result, Err(Error::Invalid("disk failed"))));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(machine.machine_enrollment().unwrap(), old);

    let mut fenced = false;
    let result = machine
        .refresh_fenced(|| {
            assert_eq!(hits.load(Ordering::SeqCst), 0);
            fenced = true;
            Ok(())
        })
        .await;
    assert!(result.is_err());
    assert!(fenced);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(machine.machine_enrollment().is_err());
    assert!(machine.refresh().await.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

pub(super) fn assert_refresh(headers: &HeaderMap, credentials: &Value) {
    let expected = format!(
        "Bearer {}",
        credentials["data"]["refresh_token"].as_str().unwrap()
    );
    assert!(
        headers
            .get("authorization")
            .is_some_and(|header| header == expected.as_str())
    );
}
