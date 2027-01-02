//! Measure registration separately from the CLI packaging fixture. No production cache.
use super::{Origin, SourceCase, claim_task, insert_task, success};
use serde_json::Value;
use std::{collections::HashSet, time::Instant};

pub(super) async fn measure(case: &SourceCase<'_>, origin: &Origin) {
    let mut receipts = HashSet::new();
    let mut attachments = HashSet::new();
    let mut bytes = 0;
    let mut claim_time = std::time::Duration::ZERO;
    let start = Instant::now();
    for _ in 0..7 {
        let task = insert_task(&mut case.fixture.pool.acquire().await.unwrap()).await;
        let before = Instant::now();
        let claim = claim_task(&case.fixture, &case.worker, &task).await;
        claim_time += before.elapsed();
        let receipt = register(case, origin, &task, &claim).await;
        bytes += case.archive.len();
        let id = receipt["capture_id"].as_str().unwrap();
        let archive = receipt["archive_attachment_id"].as_str().unwrap();
        assert!(receipts.insert(id.to_owned()));
        assert!(attachments.insert(archive.to_owned()));
        let attempt = claim["id"].as_str().unwrap();
        let hold = super::hold_capture(&case.fixture, &task, attempt, id).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let verified = hold.verify(&case.gateway.maintenance, deadline).await;
        super::load_under_fence(&case.fixture, &task, attempt, id, &[verified])
            .await
            .unwrap();
        hold.release(&mut case.fixture.pool.acquire().await.unwrap())
            .await
            .unwrap();
    }
    println!(
        "CL-1086 captures={} attachments={} PUT payload bytes={bytes} claim time={claim_time:?} elapsed={:?}",
        receipts.len(),
        attachments.len(),
        start.elapsed()
    );
}

pub(super) async fn register(
    case: &SourceCase<'_>,
    origin: &Origin,
    task: &str,
    claim: &Value,
) -> Value {
    let context = case.registration();
    let upload = case
        .gateway
        .put(
            &case.fixture,
            &case.worker.issuer_id,
            task,
            case.archive,
            true,
        )
        .await;
    let admission = context.admission().await;
    let args = context.attest(&admission, task, claim, &upload);
    let receipt = success(context.register(origin, &admission, &args).await);
    assert_eq!(receipt["sha256"], case.capture["capture"]["sha256"]);
    assert_eq!(receipt["capture_id"], upload.object_id.to_string());
    receipt
}
