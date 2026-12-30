use super::*;

#[checklist_test_pg::pg_test]
async fn receipt_retry_requires_the_original_reader_issuer() {
    let (f, reader, http, _server) = writer_http_fixture().await;
    let browser = Browser(&http, &reader);
    let args = request_args("answer");
    let done = browser.submit(ANSWER, &args).await;
    assert_eq!(done["result"]["state"], "answered");
    assert_eq!(f.count_responses().await, 1);

    assert_fresh_retry(&f, &browser, &args, &done).await;
    assert_eq!(f.count_responses().await, 1);
    let other_reader = reader::enroll_all(&f).await;
    let other_browser = Browser(&http, &other_reader);
    other_browser
        .actions(&ALL_WRITABLE_ACTIONS)
        .await;
    let before = counts(&f).await;
    refused(
        other_browser.challenge(ANSWER, &args, done["command_id"].as_str()),
        StatusCode::CONFLICT,
        Some("IDEMPOTENCY_CONFLICT"),
    )
    .await;
    assert_eq!(counts(&f).await, before);
    assert_eq!(f.count_responses().await, 1);
}

/// Pre-CL-1032 proofs recorded at a historical grant generation >= 2 stay intact
/// and fail closed with IDEMPOTENCY_CONFLICT on retry under unified generation 1.
#[checklist_test_pg::pg_test]
async fn legacy_pre_cutover_generation_receipt_retry_returns_idempotency_conflict() {
    let (f, reader, http, _server) = writer_http_fixture().await;
    let browser = Browser(&http, &reader);
    let args = request_args("answer");
    let done = browser.submit(ANSWER, &args).await;
    let cmd_id: uuid::Uuid = done["command_id"].as_str().unwrap().parse().unwrap();
    sqlx::query(
        "UPDATE checklist.owner_proofs
         SET signed_envelope = jsonb_set(signed_envelope, '{grant_generation}', '\"2\"'::jsonb)
         WHERE command_id=$1",
    )
    .bind(cmd_id)
    .execute(&f.pool)
    .await
    .unwrap();
    let before = counts(&f).await;
    refused(
        browser.challenge(ANSWER, &args, done["command_id"].as_str()),
        StatusCode::CONFLICT,
        Some("IDEMPOTENCY_CONFLICT"),
    )
    .await;
    assert_eq!(counts(&f).await, before);
    let preserved: String = sqlx::query_scalar(
        "SELECT signed_envelope->>'grant_generation' FROM checklist.owner_proofs WHERE command_id=$1",
    )
    .bind(cmd_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(preserved, "2");
}

pub(super) async fn assert_fresh_retry(
    f: &Fixture,
    browser: &Browser<'_>,
    args: &Value,
    done: &Value,
) {
    let before = counts(f).await;
    let retry = body(browser.challenge(ANSWER, args, done["command_id"].as_str())).await;
    let again = body(browser.signed(browser.command_with(ANSWER, args, &retry), &retry)).await;
    assert_eq!(&again, done);
    assert_eq!(counts(f).await, (before.0 + 1, before.1, before.2));
}
